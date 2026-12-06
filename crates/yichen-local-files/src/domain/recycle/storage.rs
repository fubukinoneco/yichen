use super::*;
use crate::directory_publication::DirectoryPublication;
use crate::storage::db;

// Only previously registered metadata is affected; native contents are not read.
use super::super::remote_directory_delete::{DEPENDENTS, DirectoryDeleteScopeProof, registered_set_fingerprint};

const RECYCLE_ENTITY_EXCLUSIONS: &str = "
 JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id)
 LEFT JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id'
 WHERE (d.phase='committing' AND d.manifest_json->>'kind' IN
          ('directory_recycle_set','file_recycle_set','directory_restore_set','file_restore_set')
        AND i.phase='source_started')
    OR (d.manifest_json->>'kind' IN ('directory_recycle_set','file_recycle_set')
        AND d.phase IN ('partial','applied') AND i.phase='source_recycled' AND a.state='recycled')";

const SCOPED_RECYCLE_ENTITIES: &str = "
 WITH candidates AS MATERIALIZED (
   SELECT actor_binding,operation_id,item_json,phase FROM yichen_local_files.directory_effect_items
   WHERE phase IN ('source_started','source_recycled') AND (
     yichen_local_files.recycle_exclusion_identity(item_json)=ANY($1::jsonb[])
     OR yichen_local_files.recycle_exclusion_identity(item_json) IS NULL
   )
 ) SELECT i.item_json FROM candidates i";

fn recycled_record_sql() -> String {
    format!("SELECT e.actor_binding,e.operation_id,e.request_digest,e.intent_json,e.receipt_json,q.sequence,d.manifest_json,d.manifest_digest,d.phase,e.evidence_json->'actual',to_jsonb(a),pp.proof,md.manifest_json FROM yichen_local_files.directory_effects d JOIN yichen_local_files.effects e USING(actor_binding,operation_id) JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) JOIN yichen_local_files.entity_anchors a ON a.anchor_id=d.manifest_json->>'source_anchor' {} LEFT JOIN yichen_local_files.directory_effects md ON md.actor_binding=e.actor_binding AND md.operation_id=e.intent_json->>'move_operation' WHERE e.state='applied' AND d.manifest_json->>'kind' IN ('directory_recycle_set','file_recycle_set') AND d.phase IN ('partial','applied') AND a.state='recycled' AND {}", purge::PARTIAL_PROOF_JOIN, purge::CURRENT_PRIVATE_TOKEN)
}

pub(super) fn row_entry(value: &Value) -> &Value {
    if value["directory"] == true { &value["location_json"]["entry"] } else { &value["location_json"] }
}

pub(super) fn location_with_entry(value: &Value, entry: &BoundEntry) -> Result<Value, FileError> {
    let serialized = serde_json::to_value(entry).map_err(|_| FileError::StorageIntegrity)?;
    if value["directory"] == true {
        let mut location = value["location_json"].clone();
        location["entry"] = serialized;
        Ok(location)
    } else { Ok(serialized) }
}

fn verify_digest(value: &Value, digest: &str) -> Result<(), FileError> {
    if !valid_key(digest) || hex(&Sha256::digest(serde_json::to_vec(value)
        .map_err(|_| FileError::StorageIntegrity)?)) != digest { return Err(FileError::StorageIntegrity); }
    Ok(())
}

fn bound_directory(entry: &BoundEntry) -> bool {
    entry.snapshot.directory && entry.snapshot.creation_time > 0 && entry.generation > 0
        && entry.path.last().is_none_or(|part| part.identity == entry.snapshot.identity
            && part.creation_time == Some(entry.snapshot.creation_time))
}

fn bound_entity(entry: &BoundEntry) -> bool {
    entry.snapshot.creation_time > 0 && entry.generation > 0 && !entry.path.is_empty()
        && entry.path.last().is_some_and(|part| part.identity == entry.snapshot.identity
            && part.creation_time == Some(entry.snapshot.creation_time))
}

pub(in crate::domain::recycle) fn decode_anchor_identity(value: Value) -> Result<StoredDirectoryIdentityProof, FileError> {
    // Anchor bindings use the versioned DirectoryIdentity envelope, not the
    // two-field native proof. Require its three mandatory fields exactly.
    if value.as_object().map(|fields| fields.len()) != Some(3) { return Err(FileError::StorageIntegrity); }
    let binding: publications::DirectoryIdentity = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    if binding.version != 1 || binding.creation_time <= 0 || match binding.identity {
        StoredIdentity::WindowsFileId128 { volume, file_id } => volume == 0 || file_id == [0; 16],
        StoredIdentity::WindowsFileIndex64 { volume, file_index } => volume == 0 || file_index == 0,
    } {
        return Err(FileError::StorageIntegrity);
    }
    Ok(StoredDirectoryIdentityProof { identity: binding.identity, creation_time: binding.creation_time })
}

pub(in crate::domain::recycle) fn decode_anchor_item_identity(value: &Value) -> Result<StoredDirectoryIdentityProof, FileError> {
    let directory = value.get("directory").and_then(Value::as_bool).ok_or(FileError::StorageIntegrity)?;
    let binding = value.get("binding_json").ok_or(FileError::StorageIntegrity)?;
    if directory || binding.get("version").is_some() { return decode_anchor_identity(binding.clone()); }
    // Current overwrite-created file anchors use the exact two-field native
    // identity proof. A directory must still carry its versioned envelope.
    let binding: StoredDirectoryIdentityProof = serde_json::from_value(binding.clone()).map_err(|_| FileError::StorageIntegrity)?;
    if binding.creation_time <= 0 || match binding.identity {
        StoredIdentity::WindowsFileId128 { volume, file_id } => volume == 0 || file_id == [0; 16],
        StoredIdentity::WindowsFileIndex64 { volume, file_index } => volume == 0 || file_index == 0,
    } { return Err(FileError::StorageIntegrity); }
    Ok(binding)
}

pub(super) fn decode_recycle(value: Value, digest: &str) -> Result<DirectoryRecyclePlan, FileError> {
    verify_digest(&value, digest)?;
    let plan: DirectoryRecyclePlan = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    if plan.version != 1 || plan.kind != if plan.source.snapshot.directory { "directory_recycle_set" } else { "file_recycle_set" }
        || !valid_key(&plan.recycle_id)
        || !valid_key(&plan.source_anchor) || plan.item_count <= 0 || plan.item_count > i64::from(i32::MAX)
        || !bound_entity(&plan.source) || !bound_directory(&plan.source_parent)
        || plan.source_parent.root_id != plan.source.root_id || plan.source_parent.generation != plan.source.generation
        || plan.source_parent.path != plan.source.path[..plan.source.path.len() - 1]
        || plan.source_parent.snapshot.identity.scheme() != plan.source.snapshot.identity.scheme()
        || plan.source_parent.snapshot.identity.volume() != plan.source.snapshot.identity.volume() {
        return Err(FileError::StorageIntegrity);
    }
    private_proofs(&plan.private, &plan.source)?;
    if let Some(scope) = &plan.delete_scope {
        if !plan.source.snapshot.directory { return Err(FileError::StorageIntegrity); }
        scope.validate()?;
    }
    if !plan.source.snapshot.directory && (plan.item_count != 1 || plan.catalog_pending) { return Err(FileError::StorageIntegrity); }
    Ok(plan)
}

pub(super) fn decode_restore(value: Value, digest: &str) -> Result<DirectoryRestorePlan, FileError> {
    verify_digest(&value, digest)?;
    let plan: DirectoryRestorePlan = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    if plan.version != 1 || plan.kind != if plan.source.snapshot.directory { "directory_restore_set" } else { "file_restore_set" }
        || !valid_key(&plan.recycle_id)
        || !valid_key(&plan.source_anchor) || !valid_key(&plan.recycled_actor) || !valid_key(&plan.recycled_manifest_digest)
        || validate_operation(&plan.recycled_operation).is_err() || plan.item_count <= 0 || plan.item_count > i64::from(i32::MAX)
        || !bound_entity(&plan.source) || !bound_directory(&plan.parent)
        || (!plan.source.snapshot.directory && plan.item_count != 1)
        || validate_new_name(&plan.new_name).is_err() || validate_restore_destination(&plan.source, &plan.parent).is_err() {
        return Err(FileError::StorageIntegrity);
    }
    let created = private_proofs(&plan.private, &plan.source)?;
    if plan.source.path.len() != 2 || plan.source.path[0] != (BoundComponent {
        name: plan.private.name_utf16.clone(), identity: created.identity, creation_time: Some(created.creation_time) })
        || plan.source.path[1].name != plan.recycle_id.encode_utf16().collect::<Vec<_>>() {
        return Err(FileError::StorageIntegrity);
    }
    Ok(plan)
}

fn recycled_record(row: postgres::Row) -> Result<RecycledDirectory, FileError> {
    let plan = decode_recycle(row.get(6), row.get::<_, &str>(7))?;
    let snapshot: StoredSnapshot = serde_json::from_value(row.get::<_, Option<Value>>(9)
        .ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?;
    if snapshot.directory != plan.source.snapshot.directory || snapshot.identity != plan.source.snapshot.identity
        || snapshot.creation_time != plan.source.snapshot.creation_time { return Err(FileError::StorageIntegrity); }
    let source_row: Value = row.get(10);
    let source = purge::current_recycled_source(&plan, row.get::<_, &str>(0), row.get::<_, &str>(1),
        row.get::<_, &str>(7), snapshot, &source_row, row.get(11))?;
    let source_json = serde_json::to_value(&source).map_err(|_| FileError::StorageIntegrity)?;
    if source_row["anchor_id"] != plan.source_anchor || source_row["state"] != "recycled"
        || row_entry(&source_row) != &source_json
        || source_row["binding_json"]["identity"] != json!(source.snapshot.identity)
        || source_row["binding_json"]["creation_time"] != source.snapshot.creation_time {
        return Err(FileError::StorageIntegrity);
    }
    let receipt: LocalFileEffectReceipt = serde_json::from_value(row.get::<_, Option<Value>>(4)
        .ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?;
    let sequence = u64::try_from(row.get::<_, i64>(5)).map_err(|_| FileError::StorageIntegrity)?;
    let original = StoredIntent { actor_binding: row.get(0), operation_id: row.get(1), request_digest: row.get(2),
        payload: row.get(3), state: LocalFileEffectState::Applied, receipt: Some(receipt.clone()),
        accepted_sequence: Some(sequence) };
    if receipt.operation_id != original.operation_id || receipt.state != LocalFileEffectState::Applied
        || receipt.accepted_sequence != Some(sequence) || receipt.recycle_id.as_deref() != Some(plan.recycle_id.as_str())
        || original.payload["source"] != serde_json::to_value(&plan.source).map_err(|_| FileError::StorageIntegrity)? {
        return Err(FileError::StorageIntegrity);
    }
    if original.payload["action"] != json!(ServerFileAction::Delete) {
        cross_volume_move::verify_recycle_owner(row.get::<_, Option<Value>>(12).ok_or(FileError::StorageIntegrity)?,
            &original.actor_binding, &original.operation_id, &original.payload, &plan.source, &plan.recycle_id)?;
    }
    Ok(RecycledDirectory { original, plan, manifest_digest: row.get(7), source, source_row })
}

impl PostgresLocalFileStore {
    pub(super) fn unsupported_file_recycle_page(&self, after: &str, limit: u16)
        -> Result<Vec<LocalFileRecycleEntry>, FileError> {
        self.client()?.query("SELECT e.operation_id,e.intent_json,e.receipt_json,e.evidence_json,q.sequence,r.binding_json FROM yichen_local_files.effects e JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) JOIN yichen_local_files.roots r ON r.root_id=e.intent_json#>>'{source,root_id}' WHERE e.state='applied' AND e.intent_json->>'action'='delete' AND e.intent_json#>'{source,snapshot,directory}'='false'::jsonb AND e.receipt_json->>'recycle_id' ~ '^[0-9a-f]{64}$' AND e.receipt_json->>'recycle_id' COLLATE \"C\">$1 AND NOT EXISTS(SELECT 1 FROM yichen_local_files.directory_effects d WHERE d.actor_binding=e.actor_binding AND d.operation_id=e.operation_id) ORDER BY e.receipt_json->>'recycle_id' COLLATE \"C\" LIMIT $2",
            &[&after, &(i64::from(limit) + 1)]).map_err(db)?.into_iter().map(unsupported_file_record).collect()
    }

    pub(super) fn start_directory_recycle_set(&self, intent: &StoredIntent, root: &RootBinding,
        source: &BoundEntry, source_parent: &BoundEntry, private: &PrivateControlReservation, recycle_id: &str,
        delete_scope: Option<&DirectoryDeleteScopeProof>)
        -> Result<DirectoryRecyclePlan, FileError> {
        let generation = i64::try_from(root.security_generation).map_err(|_| FileError::StorageIntegrity)?;
        let key = publications::physical_key(source.path.last().ok_or(FileError::Denied)?).ok_or(FileError::Unavailable)?;
        let identity = json!(source.snapshot.identity); let birth = json!(source.snapshot.creation_time);
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        if let Some(scope) = delete_scope {
            scope.validate()?;
            let (digest, count) = registered_set_fingerprint(&mut tx, source)?;
            if !scope.matches_registered_set(&digest, count) { return Err(FileError::Conflict); }
        }
        let existing = tx.query_opt("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE root_id=$1 AND root_generation=$2 AND physical_key=$3 AND state IN ('active','moving','quarantined') FOR UPDATE",
            &[&root.root_id, &generation, &key]).map_err(db)?;
        let source_anchor = if let Some(row) = existing {
            let value: Value = row.get(0);
            if value["state"] != "active" || value["directory"] != source.snapshot.directory
                || value["binding_json"]["identity"] != identity || value["binding_json"]["creation_time"] != birth {
                return Err(FileError::Conflict);
            }
            next_revision(&value)?;
            value["anchor_id"].as_str().ok_or(FileError::StorageIntegrity)?.to_owned()
        } else if !source.snapshot.directory {
            let anchor = token()?;
            let location = serde_json::to_value(source).map_err(|_| FileError::StorageIntegrity)?;
            if tx.execute("INSERT INTO yichen_local_files.entity_anchors(anchor_id,root_id,root_generation,physical_key,binding_json,directory,location_revision,location_json,state) VALUES($1,$2,$3,$4,$5,false,1,$6,'active')",
                &[&anchor, &root.root_id, &generation, &key, &json!({"version":1,"identity":source.snapshot.identity,"creation_time":source.snapshot.creation_time}), &location]).map_err(db)? != 1 {
                return Err(FileError::Conflict);
            }
            anchor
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
        if count <= 0 || counts.get::<_, Option<bool>>(1) != Some(true) {
            return Err(FileError::Conflict);
        }
        if count > i64::from(i32::MAX) { return Err(FileError::LimitExceeded); }
        if !source.snapshot.directory && count != 1 { return Err(FileError::StorageIntegrity); }
        let plan = DirectoryRecyclePlan { version: 1, kind: if source.snapshot.directory { "directory_recycle_set" } else { "file_recycle_set" }.into(), source: source.clone(),
            source_parent: source_parent.clone(), private: private.clone(), recycle_id: recycle_id.into(),
            source_anchor, item_count: count, catalog_pending: counts.get(2), delete_scope: delete_scope.cloned() };
        let manifest = serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?;
        let digest = manifest_digest(&manifest)?;
        decode_recycle(manifest.clone(), &digest)?;
        insert_manifest(&mut tx, intent, &manifest, &digest)?;
        let sequence = accepted_sequence(intent)?;
        let inserted = tx.execute(&format!("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id,accepted_sequence,evidence_json) SELECT $6,$7,(row_number() OVER(ORDER BY a.anchor_id)-1)::integer,to_jsonb(a),'source_started',$7||'.recycle.'||a.anchor_id,$8,jsonb_build_object('metadata_only',true) FROM yichen_local_files.entity_anchors a WHERE {DEPENDENTS}"),
            &[&root.root_id, &generation, &key, &identity, &birth, &intent.actor_binding, &intent.operation_id, &sequence]).map_err(db)?;
        start_rows(&mut tx, intent, &manifest, count, inserted)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(plan)
    }

    pub(super) fn start_directory_restore_set(&self, intent: &StoredIntent, recycled: &RecycledDirectory,
        parent: &BoundEntry, new_name: &str) -> Result<DirectoryRestorePlan, FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let source = tx.query_opt("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE anchor_id=$1 FOR UPDATE",
            &[&recycled.plan.source_anchor]).map_err(db)?.ok_or(FileError::Conflict)?;
        let value: Value = source.get(0);
        if value != recycled.source_row || value["state"] != "recycled" { return Err(FileError::Conflict); }
        next_revision(&value)?;
        let original_manifest = serde_json::to_value(&recycled.plan).map_err(|_| FileError::StorageIntegrity)?;
        let receipt = serde_json::to_value(recycled.original.receipt.as_ref().ok_or(FileError::StorageIntegrity)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        let current: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.state='applied' AND e.request_digest=$3 AND e.receipt_json=$4 AND d.manifest_json=$5 AND d.manifest_digest=$6 AND d.phase IN ('partial','applied'))",
            &[&recycled.original.actor_binding, &recycled.original.operation_id, &recycled.original.request_digest,
                &receipt, &original_manifest, &recycled.manifest_digest]).map_err(db)?.get(0);
        if !current { return Err(FileError::Conflict); }
        purge::validate_known_purged_metadata(&mut tx, recycled)?;
        let counts = tx.query_one("SELECT count(*),bool_and(a.pending_catalog_actor IS NULL AND a.pending_catalog_operation IS NULL AND (NOT a.directory OR a.permission_binding_version=0 OR a.permission_retired_at IS NOT NULL)) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_recycled' AND a.state='recycled'",
            &[&recycled.original.actor_binding, &recycled.original.operation_id]).map_err(db)?;
        let count: i64 = counts.get(0);
        if count <= 0 || count > recycled.plan.item_count || counts.get::<_, Option<bool>>(1) != Some(true) { return Err(FileError::Conflict); }
        let plan = DirectoryRestorePlan { version: 1, kind: if recycled.source.snapshot.directory { "directory_restore_set" } else { "file_restore_set" }.into(),
            recycled_actor: recycled.original.actor_binding.clone(), recycled_operation: recycled.original.operation_id.clone(),
            recycled_manifest_digest: recycled.manifest_digest.clone(), source: recycled.source.clone(),
            private: recycled.plan.private.clone(), recycle_id: recycled.plan.recycle_id.clone(), parent: parent.clone(),
            new_name: new_name.into(), source_anchor: recycled.plan.source_anchor.clone(), item_count: count };
        let manifest = serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?;
        let digest = manifest_digest(&manifest)?;
        decode_restore(manifest.clone(), &digest)?;
        insert_manifest(&mut tx, intent, &manifest, &digest)?;
        let sequence = accepted_sequence(intent)?;
        let inserted = tx.execute("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id,accepted_sequence,evidence_json) SELECT $3,$4,(row_number() OVER(ORDER BY a.anchor_id)-1)::integer,to_jsonb(a),'source_started',$4||'.restore.'||a.anchor_id,$5,jsonb_build_object('metadata_only',true,'recycled_actor',$1::text,'recycled_operation',$2::text) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_recycled' AND a.state='recycled'",
            &[&recycled.original.actor_binding, &recycled.original.operation_id, &intent.actor_binding, &intent.operation_id, &sequence]).map_err(db)?;
        start_rows(&mut tx, intent, &manifest, count, inserted)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(plan)
    }

    pub(super) fn finish_directory_recycle_set(tx: &mut Transaction<'_>, intent: &StoredIntent,
        plan: &DirectoryRecyclePlan, actual: Option<StoredSnapshot>, now: u64) -> Result<(), FileError> {
        let entry = actual.map(|snapshot| {
            verify_actual(&plan.source, snapshot)?;
            recycled_entry(plan, snapshot)
        }).transpose()?;
        finish_rows(tx, intent, &plan.source_anchor, plan.item_count, "active", "recycled", entry,
            plan.catalog_pending, now)
    }

    pub(super) fn finish_directory_restore_set(tx: &mut Transaction<'_>, intent: &StoredIntent,
        plan: &DirectoryRestorePlan, actual: Option<StoredSnapshot>, now: u64) -> Result<(), FileError> {
        let entry = actual.map(|snapshot| {
            verify_actual(&plan.source, snapshot)?;
            Ok::<_, FileError>(restored_entry(plan, snapshot))
        }).transpose()?;
        finish_rows(tx, intent, &plan.source_anchor, plan.item_count, "recycled", "active", entry, false, now)
    }

    pub(super) fn directory_recycle_plan(&self, actor: &str, operation: &str)
        -> Result<Option<(DirectoryRecyclePlan, String)>, FileError> {
        self.client()?.query_opt("SELECT manifest_json,manifest_digest,phase FROM yichen_local_files.directory_effects WHERE actor_binding=$1 AND operation_id=$2 AND manifest_json->>'kind' IN ('directory_recycle_set','file_recycle_set')",
            &[&actor, &operation]).map_err(db)?.map(|row| Ok((decode_recycle(row.get(0), row.get::<_, &str>(1))?, row.get(2)))).transpose()
    }

    pub(super) fn ack_directory_recycle_catalog(&self, intent: &StoredIntent, plan: &DirectoryRecyclePlan)
        -> Result<(), FileError> {
        let manifest = serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?;
        let receipt = serde_json::to_value(intent.receipt.as_ref().ok_or(FileError::StorageIntegrity)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        if self.client()?.execute("UPDATE yichen_local_files.directory_effects d SET phase='applied' WHERE d.actor_binding=$1 AND d.operation_id=$2 AND d.phase IN ('partial','applied') AND d.manifest_json=$3 AND EXISTS(SELECT 1 FROM yichen_local_files.effects e WHERE e.actor_binding=d.actor_binding AND e.operation_id=d.operation_id AND e.state='applied' AND e.request_digest=$4 AND e.receipt_json=$5)",
            &[&intent.actor_binding, &intent.operation_id, &manifest, &intent.request_digest, &receipt]).map_err(db)? != 1 {
            return Err(FileError::EffectUncertain);
        }
        Ok(())
    }

    pub(super) fn recycled_directory_page(&self, after: &str, limit: u16)
        -> Result<Vec<RecycledDirectory>, FileError> {
        self.client()?.query(&format!("{} AND d.manifest_json->>'recycle_id' COLLATE \"C\">$1 ORDER BY d.manifest_json->>'recycle_id' COLLATE \"C\" LIMIT $2", recycled_record_sql()),
            &[&after, &(i64::from(limit) + 1)]).map_err(db)?.into_iter().map(recycled_record).collect()
    }

    pub(super) fn recycled_directory(&self, recycle_id: &str) -> Result<Option<RecycledDirectory>, FileError> {
        self.client()?.query_opt(&format!("{} AND d.manifest_json->>'recycle_id'=$1", recycled_record_sql()),
            &[&recycle_id]).map_err(db)?.map(recycled_record).transpose()
    }

    pub(in crate::domain) fn directory_recycle_exclusions(&self, entities: Option<&[StoredIdentity]>)
        -> Result<Vec<PrivateControlExclusion>, FileError> {
        let mut client = self.client()?;
        let mut exclusions = Vec::new();
        for row in client.query("SELECT manifest_json,manifest_digest FROM yichen_local_files.directory_effects WHERE phase='committing' AND manifest_json->>'kind' IN ('directory_recycle_set','file_recycle_set','directory_restore_set','file_restore_set')", &[]).map_err(db)? {
            let value: Value = row.get(0); let digest: &str = row.get(1);
            let (source, private, public_slot, recycle_id) = if value["kind"] == "directory_recycle_set" || value["kind"] == "file_recycle_set" {
                let plan = decode_recycle(value, digest)?;
                let name = plan.source.path.last().ok_or(FileError::StorageIntegrity)?.name.clone();
                (plan.source, plan.private, (plan.source_parent.snapshot, name), plan.recycle_id)
            } else {
                let plan = decode_restore(value, digest)?;
                (plan.source, plan.private, (plan.parent.snapshot, plan.new_name.encode_utf16().collect()), plan.recycle_id)
            };
            let created = private_proofs(&private, &source)?;
            for (parent, birth, name) in [(public_slot.0.identity, public_slot.0.creation_time, public_slot.1),
                (created.identity, created.creation_time, recycle_id.encode_utf16().collect())] {
                exclusions.push(PrivateControlExclusion { parent, parent_birth: Some(birth), name_utf16: name,
                    identity: Some(source.snapshot.identity), entity_birth: Some(source.snapshot.creation_time) });
            }
        }
        // Recycled entities cannot become public by an external Windows rename.
        // A known restore releases them only after its original durable receipt.
        let rows = if let Some(identities) = entities {
            let keys = identities.iter().map(serde_json::to_value).collect::<Result<Vec<_>, _>>()
                .map_err(|_| FileError::StorageIntegrity)?;
            client.query(&format!("{SCOPED_RECYCLE_ENTITIES} {RECYCLE_ENTITY_EXCLUSIONS}"), &[&keys])
        } else {
            client.query(&format!("SELECT i.item_json FROM yichen_local_files.directory_effect_items i {RECYCLE_ENTITY_EXCLUSIONS}"), &[])
        }.map_err(db)?;
        for row in rows {
            let value: Value = row.get(0);
            let binding = decode_anchor_item_identity(&value)?;
            exclusions.push(PrivateControlExclusion { parent: binding.identity, parent_birth: Some(binding.creation_time),
                name_utf16: vec![], identity: Some(binding.identity), entity_birth: Some(binding.creation_time) });
        }
        Ok(exclusions)
    }
}

fn unsupported_file_record(row: postgres::Row) -> Result<LocalFileRecycleEntry, FileError> {
    let operation: String = row.get(0);
    let payload: Value = row.get(1);
    let receipt: LocalFileEffectReceipt = serde_json::from_value(row.get::<_, Option<Value>>(2)
        .ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)?;
    let evidence: Value = row.get::<_, Option<Value>>(3).ok_or(FileError::StorageIntegrity)?;
    let sequence = u64::try_from(row.get::<_, i64>(4)).map_err(|_| FileError::StorageIntegrity)?;
    let root: RootBinding = serde_json::from_value(row.get(5)).map_err(|_| FileError::StorageIntegrity)?;
    let source: BoundEntry = serde_json::from_value(payload["source"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    let actual: StoredSnapshot = serde_json::from_value(evidence["actual"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    let recycle_id = receipt.recycle_id.as_deref().filter(|key| valid_key(key)).ok_or(FileError::StorageIntegrity)?;
    if receipt.operation_id != operation || receipt.state != LocalFileEffectState::Applied
        || receipt.accepted_sequence != Some(sequence) || sequence == 0 || receipt.failure.is_some() || receipt.entry.is_some()
        || !bound_entity(&source) || source.snapshot.directory || actual.directory
        || actual.identity != source.snapshot.identity || actual.creation_time != source.snapshot.creation_time
        || evidence["intent"]["source"] != payload["source"] || evidence["intent"]["recycle_id"] != recycle_id
        || evidence["intent"]["root"] != source.root_id || evidence["intent"]["generation"] != source.generation {
        return Err(FileError::StorageIntegrity);
    }
    Ok(LocalFileRecycleEntry { recycle_id: recycle_id.into(), operation_id: operation,
        root_id: source.root_id.clone(), name: display_name(&OsString::from_wide(&source.path.last().unwrap().name)),
        revision: object_revision(actual), kind: LocalFileEntryKind::File,
        original_location: original_location(&root, &source), availability: LocalFileRecycleAvailability::UnsupportedEvidence })
}

fn accepted_sequence(intent: &StoredIntent) -> Result<i64, FileError> {
    i64::try_from(intent.accepted_sequence.ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)
}

fn manifest_digest(manifest: &Value) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(manifest).map_err(|_| FileError::StorageIntegrity)?)))
}

fn insert_manifest(tx: &mut Transaction<'_>, intent: &StoredIntent, manifest: &Value, digest: &str) -> Result<(), FileError> {
    tx.execute("INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'committing')",
        &[&intent.actor_binding, &intent.operation_id, &digest, &manifest]).map_err(db)?;
    Ok(())
}

fn start_rows(tx: &mut Transaction<'_>, intent: &StoredIntent, manifest: &Value, count: i64, inserted: u64)
    -> Result<(), FileError> {
    if count <= 0 || inserted != count as u64 { return Err(FileError::Conflict); }
    if tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='moving' FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_started' AND a.anchor_id=i.item_json->>'anchor_id' AND to_jsonb(a)=i.item_json",
        &[&intent.actor_binding, &intent.operation_id]).map_err(db)? != inserted { return Err(FileError::Conflict); }
    if tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared'",
        &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &manifest]).map_err(db)? != 1 {
        return Err(FileError::EffectUncertain);
    }
    Ok(())
}

fn next_revision(value: &Value) -> Result<i64, FileError> {
    value["location_revision"].as_i64().filter(|revision| *revision > 0).and_then(|revision| revision.checked_add(1))
        .ok_or(FileError::LimitExceeded)
}

fn verify_actual(source: &BoundEntry, snapshot: StoredSnapshot) -> Result<(), FileError> {
    if snapshot.directory != source.snapshot.directory || snapshot.identity != source.snapshot.identity
        || snapshot.creation_time != source.snapshot.creation_time { return Err(FileError::EffectUncertain); }
    Ok(())
}

fn finish_rows(tx: &mut Transaction<'_>, intent: &StoredIntent, source_anchor: &str, count: i64,
    refusal_state: &str, applied_state: &str, entry: Option<BoundEntry>, catalog_pending: bool, now: u64)
    -> Result<(), FileError> {
    let applied = entry.is_some();
    let state = if applied { applied_state } else { refusal_state };
    let retired_at = i64::try_from(now).map_err(|_| FileError::StorageIntegrity)?;
    if tx.execute("UPDATE yichen_local_files.entity_anchors a SET state=$3,permission_retired_at=CASE WHEN $4 AND a.directory AND a.permission_binding_version=1 THEN COALESCE(a.permission_retired_at,$5) ELSE a.permission_retired_at END FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_started' AND a.anchor_id=i.item_json->>'anchor_id' AND to_jsonb(a)=jsonb_set(i.item_json,'{state}','\"moving\"'::jsonb)",
        &[&intent.actor_binding, &intent.operation_id, &state, &applied, &retired_at]).map_err(db)? != count as u64 {
        return Err(FileError::EffectUncertain);
    }
    if let Some(entry) = entry {
        let row = tx.query_one("SELECT i.item_json,to_jsonb(a) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE i.actor_binding=$1 AND i.operation_id=$2 AND a.anchor_id=$3",
            &[&intent.actor_binding, &intent.operation_id, &source_anchor]).map_err(db)?;
        let before: Value = row.get(0); let current: Value = row.get(1);
        let location = location_with_entry(&before, &entry)?;
        let revision = next_revision(&before)?;
        let path_key = if applied_state == "active" && before["permission_binding_version"] == 1 {
            Some(directory_binding::path_key(&entry.path)?)
        } else { before["permission_path_key"].as_str().map(str::to_owned) };
        if tx.execute("UPDATE yichen_local_files.entity_anchors a SET location_json=$2,location_revision=$3,permission_path_key=$4 WHERE anchor_id=$1 AND to_jsonb(a)=$5",
            &[&source_anchor, &location, &revision, &path_key, &current]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
    }
    let item_phase = if !applied { "refused" } else if applied_state == "recycled" { "source_recycled" } else { "destination_applied" };
    if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2 AND phase='source_started'",
        &[&intent.actor_binding, &intent.operation_id, &item_phase]).map_err(db)? != count as u64 { return Err(FileError::EffectUncertain); }
    let phase = if !applied { "ready" } else if catalog_pending { "partial" } else { "applied" };
    if tx.execute("UPDATE yichen_local_files.directory_effects SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2 AND phase='committing'",
        &[&intent.actor_binding, &intent.operation_id, &phase]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
    Ok(())
}

#[cfg(test)]
mod anchor_identity_tests {
    use super::*;

    #[test]
    #[ignore = "requires prepared PostgreSQL Windows runtime; isolated SQL, no file effects"]
    fn recycle_lookup_and_purge_order_stay_bounded_without_dropping_proofs() {
        use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
            PostgresProcessManager, WorkspaceDatabaseKey};
        use yichen_runtime::StopReason;

        let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").unwrap())
            .canonicalize().unwrap();
        let root = std::env::temp_dir().join(format!("yichen-recycle-lookups-{}", token().unwrap()));
        std::fs::create_dir(&root).expect("fresh fixture root");
        let cluster = root.canonicalize().unwrap().join("cluster");
        let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
        PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
        let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
        manager.start().unwrap();
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("d".repeat(32)).unwrap();
        let target = DatabaseTarget::workspace(&key);
        catalog.ensure_workspace_database(&key).unwrap();
        catalog.apply_migrations(&target, &crate::local_files_migration_set().unwrap()).unwrap();
        let mut inspect = catalog.connect(&target).unwrap();
        let store = PostgresLocalFileStore::new(catalog.connect(&target).unwrap(), catalog.connect(&target).unwrap());
        inspect.batch_execute("INSERT INTO yichen_local_files.roots VALUES ('other-root',1,'{}');
            INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state)
            VALUES ('other-actor','recycle','test','{}','applied'), ('owner','purge','test','{}','effect_started');
            INSERT INTO yichen_local_files.directory_effects VALUES
            ('other-actor','recycle','test','{\"kind\":\"directory_recycle_set\"}','applied'),
            ('owner','purge','test','{\"kind\":\"directory_recycle_purge\"}','committing');").unwrap();

        let add_recycled = |client: &mut postgres::Client, from: i32, to: i32| {
            client.execute("WITH anchors AS (
                INSERT INTO yichen_local_files.entity_anchors(anchor_id,root_id,root_generation,physical_key,binding_json,directory,location_revision,location_json,state)
                SELECT n::text,'other-root',1,n::text,jsonb_build_object('version',1,'creation_time',41,
                  'identity',jsonb_build_object('scheme','windows_file_index_64','volume',7,'file_index',n)),true,1,'{}','recycled'
                FROM generate_series($1::integer,$2::integer) n RETURNING *
              ) INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id)
                SELECT 'other-actor','recycle',a.anchor_id::integer,to_jsonb(a),'source_recycled',a.anchor_id FROM anchors a",
                &[&from, &to]).unwrap();
        };
        let identity = StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 1 };
        add_recycled(&mut inspect, 1, 1);
        assert_eq!(store.directory_recycle_exclusions(Some(&[identity])).unwrap().len(), 1);
        add_recycled(&mut inspect, 2, 2048);
        assert_eq!(store.directory_recycle_exclusions(None).unwrap().len(), 2048);
        let scoped = store.directory_recycle_exclusions(Some(&[identity])).unwrap();
        assert_eq!(scoped.len(), 1, "same-volume records at unrelated identities are not fetched");
        let mut actual = StoredSnapshot { identity, directory: true, length: 0, creation_time: 41,
            last_write_time: 42, change_time: 43, attributes: 0x10 };
        assert_eq!(LocalFileManager::assert_public_entity(&scoped, &actual), Err(FileError::Denied));
        actual.creation_time = 45;
        assert_eq!(LocalFileManager::assert_public_entity(&scoped, &actual), Ok(()));
        inspect.batch_execute("UPDATE yichen_local_files.entity_anchors SET state='active' WHERE anchor_id='1'").unwrap();
        assert!(store.directory_recycle_exclusions(Some(&[identity])).unwrap().is_empty(), "no stale cache after restore");
        inspect.batch_execute("UPDATE yichen_local_files.directory_effect_items SET item_json=item_json #- '{binding_json,identity}'
            WHERE actor_binding='other-actor' AND operation_id='recycle' AND ordinal=2").unwrap();
        assert!(matches!(store.directory_recycle_exclusions(Some(&[identity])), Err(FileError::StorageIntegrity)));

        let next = crate::recycle_purge_schema::NEXT_PURGE_ENTRY_SQL;
        for (from, to) in [(1_i32, 1024_i32), (1025, 4096)] {
            inspect.execute("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id)
                SELECT 'owner','purge',n,jsonb_build_object('kind','purge_entry','relative',
                    COALESCE((SELECT jsonb_agg(0) FROM generate_series(1,n % 8)),'[]')),
                    'planned','step-'||n FROM generate_series($1::integer,$2::integer) n", &[&from, &to]).unwrap();
            inspect.batch_execute("ANALYZE yichen_local_files.directory_effect_items").unwrap();
            let mut tx = inspect.transaction().unwrap();
            tx.batch_execute("SET LOCAL enable_seqscan=off").unwrap();
            let plan: Value = tx.query_one(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {next}"), &[&"owner", &"purge"]).unwrap().get(0);
            let child = &plan[0]["Plan"]["Plans"][0];
            assert_eq!(child["Index Name"], "directory_effect_purge_planned_order", "{plan}");
            assert_eq!(child["Actual Rows"], 1);
            assert_eq!(tx.query_one(next, &[&"owner", &"purge"]).unwrap().get::<_, i32>(0), to - 1);
            tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase='source_started' WHERE actor_binding='owner' AND operation_id='purge' AND ordinal=$1", &[&(to - 1)]).unwrap();
            assert_eq!(tx.query_one(next, &[&"owner", &"purge"]).unwrap().get::<_, i32>(0), to - 9,
                "started/Unknown row is never selected again");
            tx.commit().unwrap();
        }
        drop(store);
        drop(inspect);
        manager.stop(StopReason::ApplicationShutdown).unwrap();
    }

    fn anchor_item(identity: StoredIdentity, directory: bool, state: &str, versioned: bool) -> Value {
        let binding = if versioned { json!({"version":1,"identity":identity,"creation_time":41}) }
            else { json!({"identity":identity,"creation_time":41}) };
        let entry = BoundEntry { root_id: "root".into(), generation: 1,
            path: vec![BoundComponent { name: "uploaded.bin".encode_utf16().collect(), identity, creation_time: Some(41) }],
            snapshot: StoredSnapshot { identity, directory, creation_time: 41, length: if directory { 0 } else { 18 },
                last_write_time: 42, change_time: 43, attributes: if directory { 0x10 } else { 0x20 } },
            directory_bindings: BTreeMap::new(), root_publication: None };
        let location = if directory { json!({"version":1,"entry":entry,"display_name":"Directory","registered_sequence":null}) }
            else { json!(entry) };
        json!({"anchor_id":"a".repeat(64),"root_id":"root","root_generation":1,"physical_key":"b".repeat(64),
            "binding_json":binding,"directory":directory,"location_revision":1,"location_json":location,"state":state,
            "published":false,"publication_epoch":0,"sharing_stopped":false,"sharing_revision":1,
            "pending_catalog_actor":null,"pending_catalog_operation":null,"permission_binding_version":0,
            "permission_path_key":null,"permission_retired_at":null})
    }

    #[test]
    fn overwrite_origin_file_anchor_is_decoded_for_committing_applied_and_purge_exclusions() {
        for identity in [StoredIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] },
            StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 }] {
            // Recycle/restore retain the original active row in item_json;
            // purge captures the already-recycled row. Neither rewrites binding.
            for (consumer, original_state) in [("committing", "active"), ("applied", "active"), ("purge", "recycled")] {
                let item = anchor_item(identity, false, original_state, false);
                assert_eq!(decode_anchor_item_identity(&item).unwrap(),
                    StoredDirectoryIdentityProof { identity, creation_time: 41 }, "{consumer}");
                assert!(item["binding_json"].get("version").is_none());
            }
            for directory in [false, true] {
                let item = anchor_item(identity, directory, "active", true);
                assert_eq!(decode_anchor_item_identity(&item).unwrap(), StoredDirectoryIdentityProof { identity, creation_time: 41 });
            }
        }
    }

    #[test]
    fn recycle_anchor_item_types_and_schemas_remain_strict() {
        for identity in [StoredIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] },
            StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 }] {
            let file = anchor_item(identity, false, "active", false);
            for wrong_type in [json!(true), json!("false"), Value::Null, json!(0)] {
                let mut wrong = file.clone(); wrong["directory"] = wrong_type;
                assert_eq!(decode_anchor_item_identity(&wrong), Err(FileError::StorageIntegrity));
            }
            for field in ["directory", "binding_json"] {
                let mut missing = file.clone(); missing.as_object_mut().unwrap().remove(field);
                assert_eq!(decode_anchor_item_identity(&missing), Err(FileError::StorageIntegrity));
            }
            for (directory, versioned) in [(false, false), (false, true), (true, true)] {
                let item = anchor_item(identity, directory, "active", versioned);
                for field in ["identity", "creation_time"] {
                    let mut missing = item.clone(); missing["binding_json"].as_object_mut().unwrap().remove(field);
                    assert_eq!(decode_anchor_item_identity(&missing), Err(FileError::StorageIntegrity));
                }
                for (field, replacement) in [("version", json!(2)), ("version", json!("1")), ("version", Value::Null),
                    ("creation_time", json!(0)), ("creation_time", json!(-1)), ("creation_time", json!("41")),
                    ("identity", json!({})), ("identity", json!({"scheme":"windows_file_id_128","volume":7,"file_index":9})),
                    ("identity", json!(StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 0 })),
                    ("identity", json!(StoredIdentity::WindowsFileIndex64 { volume: 0, file_index: 9 })),
                    ("identity", json!(StoredIdentity::WindowsFileId128 { volume: 7, file_id: [0; 16] })),
                    ("identity", json!(StoredIdentity::WindowsFileId128 { volume: 0, file_id: [9; 16] }))] {
                    let mut wrong = item.clone(); wrong["binding_json"][field] = replacement;
                    assert_eq!(decode_anchor_item_identity(&wrong), Err(FileError::StorageIntegrity));
                }
                let mut extra = item.clone(); extra["binding_json"]["unexpected"] = json!(true);
                assert_eq!(decode_anchor_item_identity(&extra), Err(FileError::StorageIntegrity));
                let mut nested = item.clone(); nested["binding_json"]["identity"]["unexpected"] = json!(true);
                assert_eq!(decode_anchor_item_identity(&nested), Err(FileError::StorageIntegrity));
                if directory {
                    let mut missing = item.clone(); missing["binding_json"].as_object_mut().unwrap().remove("version");
                    assert_eq!(decode_anchor_item_identity(&missing), Err(FileError::StorageIntegrity));
                }
            }
        }
    }

    #[test]
    fn recycled_anchor_identity_uses_versioned_schema_and_real_identity_width() {
        for identity in [StoredIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] },
            StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 }] {
            let value = json!({"version":1,"identity":identity,"creation_time":41});
            assert_eq!(decode_anchor_identity(value.clone()).unwrap(), StoredDirectoryIdentityProof { identity, creation_time: 41 });
            for (field, replacement) in [("version", json!(2)), ("version", json!("1")),
                ("creation_time", json!(0)), ("creation_time", json!(-1)), ("identity", json!({})),
                ("identity", json!({"scheme":"windows_file_id_128","volume":7,"file_index":9})),
                ("identity", json!({"scheme":"windows_file_index_64","volume":7,"file_index":0})),
                ("identity", json!(StoredIdentity::WindowsFileId128 { volume: 7, file_id: [0; 16] })),
                ("identity", json!(StoredIdentity::WindowsFileId128 { volume: 0, file_id: [9; 16] })),
                ("identity", json!(StoredIdentity::WindowsFileIndex64 { volume: 0, file_index: 9 }))] {
                let mut wrong = value.clone(); wrong[field] = replacement;
                assert_eq!(decode_anchor_identity(wrong), Err(FileError::StorageIntegrity));
            }
            for field in ["version", "identity", "creation_time"] {
                let mut missing = value.clone(); missing.as_object_mut().unwrap().remove(field);
                assert_eq!(decode_anchor_identity(missing), Err(FileError::StorageIntegrity));
            }
            let mut extra = value.clone(); extra["unproven"] = json!(true);
            assert_eq!(decode_anchor_identity(extra), Err(FileError::StorageIntegrity));
            let mut nested = value; nested["identity"]["unproven"] = json!(true);
            assert_eq!(decode_anchor_identity(nested), Err(FileError::StorageIntegrity));
        }
    }
}
