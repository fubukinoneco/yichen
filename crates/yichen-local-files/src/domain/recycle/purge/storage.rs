use super::*;
use crate::storage::db;
use postgres::{GenericClient, Transaction};

const ORIGINAL_METADATA: &str = "i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_recycled'";
const NON_INVENTORY_ATTRIBUTES: i64 = 0x1000 | 0x40000 | 0x400000 | 0x400;

pub(super) fn decode_purge(value: Value, digest: &str) -> Result<DirectoryPurgePlan, FileError> {
    if !valid_key(digest) || manifest_digest(&value)? != digest { return Err(FileError::StorageIntegrity); }
    let plan: DirectoryPurgePlan = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    let created = private_proofs(&plan.private, &plan.source)?;
    if plan.version != purge_version(plan.source.snapshot.identity) || plan.kind != "directory_recycle_purge" || !valid_key(&plan.recycled_actor)
        || validate_operation(&plan.recycled_operation).is_err() || !valid_key(&plan.recycled_manifest_digest)
        || !valid_key(&plan.recycle_id) || !valid_key(&plan.source_anchor) || plan.metadata_count <= 0
        || plan.metadata_count >= i64::from(i32::MAX)
        || plan.source.snapshot.creation_time <= 0 || plan.source.snapshot.attributes & 0x400 != 0
        || plan.source.path.len() != 2 || plan.source.path[0] != (BoundComponent { name: plan.private.name_utf16.clone(),
            identity: created.identity, creation_time: Some(created.creation_time) })
        || plan.source.path[1] != (BoundComponent { name: plan.recycle_id.encode_utf16().collect(),
            identity: plan.source.snapshot.identity, creation_time: Some(plan.source.snapshot.creation_time) }) {
        return Err(FileError::StorageIntegrity);
    }
    Ok(plan)
}

fn manifest_digest(value: &Value) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(serde_json::to_vec(value).map_err(|_| FileError::StorageIntegrity)?)))
}

fn sequence(intent: &StoredIntent) -> Result<i64, FileError> {
    i64::try_from(intent.accepted_sequence.ok_or(FileError::StorageIntegrity)?).map_err(|_| FileError::StorageIntegrity)
}

fn progress(value: Value) -> Result<LocalFileRecyclePurgeProgress, FileError> {
    let value: LocalFileRecyclePurgeProgress = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    if value.removed > value.manifested || value.manifested > i32::MAX as u64 { return Err(FileError::StorageIntegrity); }
    Ok(value)
}

fn inventory(value: Value) -> Result<PurgeInventoryItem, FileError> {
    let item: PurgeInventoryItem = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    if item.version != purge_version(item.snapshot.identity) || item.kind != "purge_entry" || item.snapshot.creation_time <= 0
        || item.relative.last().is_some_and(|leaf| leaf.snapshot != item.snapshot)
        || item.relative.iter().any(|part| part.name.is_empty() || part.name.iter().any(|c| matches!(*c, 0 | 47 | 58 | 92))
            || part.name == [46] || part.name == [46, 46] || part.snapshot.creation_time <= 0
            || part.snapshot.identity.scheme() != item.snapshot.identity.scheme()
            || part.snapshot.identity.volume() != item.snapshot.identity.volume()) {
        return Err(FileError::StorageIntegrity);
    }
    Ok(item)
}

fn purge_version(identity: StoredIdentity) -> u16 {
    match identity {
        StoredIdentity::WindowsFileId128 { .. } => 1,
        StoredIdentity::WindowsFileIndex64 { .. } => 2,
    }
}

fn live_effect<C: GenericClient>(client: &mut C, intent: &StoredIntent) -> Result<Value, FileError> {
    let row = client.query_opt("SELECT e.evidence_json FROM yichen_local_files.effects e JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.request_digest=$3 AND e.state='effect_started' AND e.receipt_json IS NULL AND q.sequence=$4 AND d.manifest_json->>'kind'='directory_recycle_purge' AND d.phase IN ('planning','ready','committing') FOR UPDATE OF e,d",
        &[&intent.actor_binding, &intent.operation_id, &intent.request_digest, &sequence(intent)?]).map_err(db)?
        .ok_or(FileError::EffectUncertain)?;
    row.get::<_, Option<Value>>(0).ok_or(FileError::StorageIntegrity)
}

fn update_progress(tx: &mut Transaction<'_>, intent: &StoredIntent, evidence: &Value,
    next: &LocalFileRecyclePurgeProgress) -> Result<(), FileError> {
    if tx.execute("UPDATE yichen_local_files.effects SET evidence_json=jsonb_set(evidence_json,'{purge_progress}',$4) WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='effect_started' AND receipt_json IS NULL AND evidence_json=$5",
        &[&intent.actor_binding, &intent.operation_id, &intent.request_digest,
            &serde_json::to_value(next).map_err(|_| FileError::StorageIntegrity)?, &evidence]).map_err(db)? != 1 {
        return Err(FileError::EffectUncertain);
    }
    Ok(())
}

/// Purged anchors are accepted only through a known original purge receipt and
/// its metadata row plus matching single native inventory retirement evidence.
pub(in crate::domain::recycle) fn known_purged_metadata<C: GenericClient>(client: &mut C, recycled: &RecycledDirectory)
    -> Result<(), FileError> {
    let row = client.query_one(&format!(r#"SELECT count(*),bool_and(
      a.state='recycled' OR (a.state='purged' AND EXISTS(
       SELECT 1 FROM yichen_local_files.directory_effect_items p
       JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id)
       JOIN yichen_local_files.effects e USING(actor_binding,operation_id)
       JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id)
       WHERE p.item_json->>'anchor_id'=a.anchor_id AND p.phase='source_purged'
        AND p.evidence_json->'metadata_only'='true'::jsonb
        AND d.manifest_json->>'kind'='directory_recycle_purge'
        AND d.manifest_json->>'recycled_actor'=$1 AND d.manifest_json->>'recycled_operation'=$2
        AND d.manifest_json->>'recycled_manifest_digest'=$3
        AND d.phase IN ('partial','applied') AND e.state='applied' AND e.receipt_json->>'state'='applied'
        AND e.receipt_json->>'operation_id'=e.operation_id
        AND e.receipt_json->'accepted_sequence'=to_jsonb(q.sequence)
        AND e.evidence_json#>>'{{purge_outcome,state}}' IN ('completed','partial','cancelled')
        AND EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items n
         WHERE n.actor_binding=p.actor_binding AND n.operation_id=p.operation_id
          AND n.item_json->>'kind'='purge_entry' AND n.phase='source_purged'
          AND n.evidence_json->'native_known'='true'::jsonb
          AND n.item_json#>'{{snapshot,identity}}'=p.item_json#>'{{binding_json,identity}}'
          AND n.item_json#>'{{snapshot,creation_time}}'=p.item_json#>'{{binding_json,creation_time}}'))))
      FROM yichen_local_files.directory_effect_items i
      JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id'
      WHERE {ORIGINAL_METADATA}"#),
        &[&recycled.original.actor_binding, &recycled.original.operation_id, &recycled.manifest_digest]).map_err(db)?;
    if row.get::<_, i64>(0) != recycled.plan.item_count || row.get::<_, Option<bool>>(1) != Some(true) {
        return Err(FileError::Conflict);
    }
    Ok(())
}

impl PostgresLocalFileStore {
    pub(super) fn purge_operations(&self, actor: &str, limit: u16) -> Result<Vec<String>, FileError> {
        self.client()?.query("SELECT e.operation_id FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.intent_json->>'kind'='directory_recycle_purge' ORDER BY q.sequence DESC NULLS LAST,e.operation_id DESC LIMIT $2",
            &[&actor, &i64::from(limit)]).map_err(db).map(|rows| rows.into_iter().map(|row| row.get(0)).collect())
    }

    pub(super) fn purge_cancel_requested(&self, intent: &StoredIntent) -> Result<bool, FileError> {
        cancellation_requested(self.purge_evidence(intent)?.as_ref())
    }

    pub(super) fn request_purge_cancel(&self, actor: &str, operation: &str, expected: &LocalFileRecyclePurgeReceipt)
        -> Result<(), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let row = tx.query_opt("SELECT e.state,e.evidence_json,e.receipt_json,q.sequence FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.intent_json->>'kind'='directory_recycle_purge' FOR UPDATE OF e",
            &[&actor, &operation]).map_err(db)?.ok_or(FileError::NotFound)?;
        let state: LocalFileEffectState = serde_json::from_value(json!(row.get::<_, &str>(0))).map_err(|_| FileError::StorageIntegrity)?;
        let evidence: Option<Value> = row.get(1);
        let sequence = row.get::<_, Option<i64>>(3).map(u64::try_from).transpose().map_err(|_| FileError::StorageIntegrity)?;
        let current_progress = evidence.as_ref().and_then(|value| value.get("purge_progress")).cloned()
            .map(progress).transpose()?.unwrap_or(LocalFileRecyclePurgeProgress { manifested: 0, removed: 0, inventory_complete: false });
        if state != expected.effect.state || sequence != expected.effect.accepted_sequence || row.get::<_, Option<Value>>(2).is_some()
            || current_progress != expected.progress || cancellation_requested(evidence.as_ref())? {
            return Err(FileError::Conflict);
        }
        if tx.execute("UPDATE yichen_local_files.effects SET evidence_json=jsonb_set(COALESCE(evidence_json,'{}'::jsonb),'{purge_cancel_requested}','true'::jsonb) WHERE actor_binding=$1 AND operation_id=$2 AND state IN ('prepared','effect_started') AND receipt_json IS NULL",
            &[&actor, &operation]).map_err(db)? != 1 { return Err(FileError::Conflict); }
        tx.commit().map_err(db)
    }
    pub(super) fn purge_projection(&self, actor: &str, operation: &str)
        -> Result<Option<(StoredIntent, Option<Value>)>, FileError> {
        self.client()?.query_opt("SELECT e.request_digest,e.intent_json,e.state,e.receipt_json,q.sequence,e.evidence_json FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2",
            &[&actor, &operation]).map_err(db)?.map(|row| {
                let accepted_sequence = row.get::<_, Option<i64>>(4).map(|value|
                    u64::try_from(value).ok().filter(|value| *value > 0).ok_or(FileError::StorageIntegrity)).transpose()?;
                let receipt = row.get::<_, Option<Value>>(3).map(|value|
                    serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)).transpose()?;
                let state = serde_json::from_value(json!(row.get::<_, &str>(2))).map_err(|_| FileError::StorageIntegrity)?;
                Ok((StoredIntent { actor_binding: actor.into(), operation_id: operation.into(), request_digest: row.get(0),
                    payload: row.get(1), state, receipt, accepted_sequence }, row.get(5)))
            }).transpose()
    }

    pub(super) fn purge_evidence(&self, intent: &StoredIntent) -> Result<Option<Value>, FileError> {
        self.client()?.query_opt("SELECT evidence_json FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest]).map_err(db)?
            .ok_or(FileError::StorageIntegrity).map(|row| row.get(0))
    }

    pub(super) fn purge_progress(&self, intent: &StoredIntent) -> Result<LocalFileRecyclePurgeProgress, FileError> {
        progress(self.purge_evidence(intent)?.ok_or(FileError::StorageIntegrity)?["purge_progress"].clone())
    }

    pub(super) fn start_directory_purge(&self, intent: &StoredIntent, root: &RootBinding, recycled: &RecycledDirectory)
        -> Result<DirectoryPurgePlan, FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        root_lock(&mut tx, &root.root_id)?;
        let current_root = Self::load_root(&mut tx, &root.root_id)?;
        qualify_writable_root(&current_root)?;
        if current_root.identity != root.identity || current_root.security_generation != root.security_generation
            || current_root.private_control != root.private_control || current_root.network != root.network
            || current_root.trusted_source_utf16 != root.trusted_source_utf16 { return Err(FileError::StaleReference); }
        let source = tx.query_opt("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE anchor_id=$1 FOR UPDATE",
            &[&recycled.plan.source_anchor]).map_err(db)?.ok_or(FileError::Conflict)?;
        if source.get::<_, Value>(0) != recycled.source_row { return Err(FileError::Conflict); }
        let original = serde_json::to_value(recycled.original.receipt.as_ref().ok_or(FileError::StorageIntegrity)?)
            .map_err(|_| FileError::StorageIntegrity)?;
        let current: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE e.actor_binding=$1 AND e.operation_id=$2 AND e.state='applied' AND e.request_digest=$3 AND e.receipt_json=$4 AND d.manifest_digest=$5 AND d.manifest_json=$6 AND d.phase IN ('partial','applied'))",
            &[&recycled.original.actor_binding, &recycled.original.operation_id, &recycled.original.request_digest,
                &original, &recycled.manifest_digest, &serde_json::to_value(&recycled.plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?.get(0);
        if !current { return Err(FileError::Conflict); }
        known_purged_metadata(&mut tx, recycled)?;
        let counts = tx.query_one(&format!("SELECT count(*),bool_and(a.pending_catalog_actor IS NULL AND a.pending_catalog_operation IS NULL AND (NOT a.directory OR a.permission_binding_version=0 OR a.permission_retired_at IS NOT NULL)) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE {ORIGINAL_METADATA} AND a.state='recycled'"),
            &[&recycled.original.actor_binding, &recycled.original.operation_id]).map_err(db)?;
        let count: i64 = counts.get(0);
        if count <= 0 || counts.get::<_, Option<bool>>(1) != Some(true) { return Err(FileError::Conflict); }
        if count >= i64::from(i32::MAX) { return Err(FileError::LimitExceeded); }
        let plan = DirectoryPurgePlan { version: purge_version(recycled.source.snapshot.identity), kind: "directory_recycle_purge".into(),
            recycled_actor: recycled.original.actor_binding.clone(), recycled_operation: recycled.original.operation_id.clone(),
            recycled_manifest_digest: recycled.manifest_digest.clone(), source: recycled.source.clone(),
            private: recycled.plan.private.clone(), recycle_id: recycled.plan.recycle_id.clone(),
            source_anchor: recycled.plan.source_anchor.clone(), metadata_count: count };
        let manifest = serde_json::to_value(&plan).map_err(|_| FileError::StorageIntegrity)?;
        let digest = manifest_digest(&manifest)?;
        decode_purge(manifest.clone(), &digest)?;
        tx.execute("INSERT INTO yichen_local_files.directory_effects VALUES($1,$2,$3,$4,'planning')",
            &[&intent.actor_binding, &intent.operation_id, &digest, &manifest]).map_err(db)?;
        let inserted = tx.execute(&format!("INSERT INTO yichen_local_files.directory_effect_items(actor_binding,operation_id,ordinal,item_json,phase,phase_operation_id,accepted_sequence,evidence_json) SELECT $3,$4,(row_number() OVER(ORDER BY a.anchor_id)-1)::integer,to_jsonb(a),'source_started',$4||'.purge.meta.'||a.anchor_id,$5,jsonb_build_object('metadata_only',true) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE {ORIGINAL_METADATA} AND a.state='recycled'"),
            &[&recycled.original.actor_binding, &recycled.original.operation_id, &intent.actor_binding, &intent.operation_id, &sequence(intent)?]).map_err(db)?;
        if inserted != count as u64 || tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='moving' FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.evidence_json->'metadata_only'='true'::jsonb AND a.anchor_id=i.item_json->>'anchor_id' AND to_jsonb(a)=i.item_json",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)? != inserted { return Err(FileError::Conflict); }
        let root_item = PurgeInventoryItem { version: plan.version, kind: "purge_entry".into(), relative: Vec::new(), snapshot: plan.source.snapshot };
        let root_ordinal = i32::try_from(count).map_err(|_| FileError::LimitExceeded)?;
        tx.execute("INSERT INTO yichen_local_files.directory_effect_items VALUES($1,$2,$3,$4,'planned',$5,$6,$7)",
            &[&intent.actor_binding, &intent.operation_id, &root_ordinal,
                &serde_json::to_value(root_item).map_err(|_| FileError::StorageIntegrity)?,
                &format!("{}.purge.entry.{root_ordinal}", intent.operation_id), &sequence(intent)?,
                &json!({"inventory_complete":false})]).map_err(db)?;
        let initial = LocalFileRecyclePurgeProgress { manifested: 1, removed: 0, inventory_complete: false };
        if tx.execute("UPDATE yichen_local_files.effects SET state='effect_started',evidence_json=$4||jsonb_build_object('purge_cancel_requested',COALESCE(evidence_json->'purge_cancel_requested','false'::jsonb)) WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$3 AND state='prepared' AND receipt_json IS NULL",
            &[&intent.actor_binding, &intent.operation_id, &intent.request_digest,
                &json!({"directory_purge":manifest,"purge_progress":initial})]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        tx.commit().map_err(|_| FileError::EffectUncertain)?;
        Ok(plan)
    }

    pub(super) fn next_purge_inventory_directory(&self, intent: &StoredIntent) -> Result<Option<(i32, PurgeInventoryItem)>, FileError> {
        self.client()?.query_opt("SELECT ordinal,item_json FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND item_json->>'kind'='purge_entry' AND phase='planned' AND evidence_json->'inventory_complete'='false'::jsonb AND item_json#>'{snapshot,directory}'='true'::jsonb AND COALESCE((item_json#>>'{relative,-1,reparse_tag}')::bigint,0)=0 AND ((item_json#>>'{snapshot,attributes}')::bigint & $3)=0 ORDER BY ordinal LIMIT 1",
            &[&intent.actor_binding, &intent.operation_id, &NON_INVENTORY_ATTRIBUTES]).map_err(db)?
            .map(|row| Ok((row.get(0), inventory(row.get(1))?))).transpose()
    }

    pub(super) fn record_purge_inventory_page(&self, intent: &StoredIntent, plan: &DirectoryPurgePlan, ordinal: i32,
        parent: &PurgeInventoryItem, entries: &[PurgeEntry], complete: bool) -> Result<(), FileError> {
        if entries.len() > 64 || (complete && !entries.is_empty()) { return Err(FileError::StorageIntegrity); }
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let evidence = live_effect(&mut tx, intent)?;
        let mut next = progress(evidence["purge_progress"].clone())?;
        if next.inventory_complete { return Err(FileError::Conflict); }
        let current: bool = tx.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND item_json=$4 AND phase='planned' AND evidence_json->'inventory_complete'='false'::jsonb)",
            &[&intent.actor_binding, &intent.operation_id, &ordinal, &serde_json::to_value(parent).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)?.get(0);
        if !current { return Err(FileError::Conflict); }
        for entry in entries {
            let item_ordinal = plan.metadata_count.checked_add(i64::try_from(next.manifested).map_err(|_| FileError::LimitExceeded)?)
                .and_then(|value| i32::try_from(value).ok()).ok_or(FileError::LimitExceeded)?;
            let mut relative = parent.relative.clone(); relative.push(entry.clone());
            let item = PurgeInventoryItem { version: plan.version, kind: "purge_entry".into(), relative, snapshot: entry.snapshot };
            inventory(serde_json::to_value(&item).map_err(|_| FileError::StorageIntegrity)?)?;
            tx.execute("INSERT INTO yichen_local_files.directory_effect_items VALUES($1,$2,$3,$4,'planned',$5,$6,$7)",
                &[&intent.actor_binding, &intent.operation_id, &item_ordinal,
                    &serde_json::to_value(item).map_err(|_| FileError::StorageIntegrity)?,
                    &format!("{}.purge.entry.{item_ordinal}", intent.operation_id), &sequence(intent)?,
                    &json!({"inventory_complete":false})]).map_err(db)?;
            next.manifested = next.manifested.checked_add(1).ok_or(FileError::LimitExceeded)?;
        }
        if complete && tx.execute("UPDATE yichen_local_files.directory_effect_items SET evidence_json=jsonb_set(evidence_json,'{inventory_complete}','true'::jsonb) WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND phase='planned' AND item_json=$4 AND evidence_json->'inventory_complete'='false'::jsonb",
            &[&intent.actor_binding, &intent.operation_id, &ordinal, &serde_json::to_value(parent).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::Conflict); }
        update_progress(&mut tx, intent, &evidence, &next)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn seal_directory_purge_inventory(&self, intent: &StoredIntent, plan: &DirectoryPurgePlan) -> Result<(), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let evidence = live_effect(&mut tx, intent)?;
        let mut next = progress(evidence["purge_progress"].clone())?;
        let count: i64 = tx.query_one("SELECT count(*) FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND item_json->>'kind'='purge_entry'",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?.get(0);
        if count != i64::try_from(next.manifested).map_err(|_| FileError::StorageIntegrity)? || next.removed != 0
            || self::next_inventory_in_tx(&mut tx, intent)? { return Err(FileError::Conflict); }
        next.inventory_complete = true;
        update_progress(&mut tx, intent, &evidence, &next)?;
        if tx.execute("UPDATE yichen_local_files.directory_effects SET phase='committing' WHERE actor_binding=$1 AND operation_id=$2 AND phase='planning' AND manifest_json=$3",
            &[&intent.actor_binding, &intent.operation_id, &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::Conflict); }
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn next_directory_purge_entry(&self, intent: &StoredIntent) -> Result<Option<(i32, PurgeInventoryItem)>, FileError> {
        self.client()?.query_opt("SELECT ordinal,item_json FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND item_json->>'kind'='purge_entry' AND phase='planned' ORDER BY jsonb_array_length(item_json->'relative') DESC,ordinal DESC LIMIT 1",
            &[&intent.actor_binding, &intent.operation_id]).map_err(db)?
            .map(|row| Ok((row.get(0), inventory(row.get(1))?))).transpose()
    }

    pub(super) fn start_directory_purge_entry(&self, intent: &StoredIntent, ordinal: i32, item: &PurgeInventoryItem) -> Result<(), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let evidence = live_effect(&mut tx, intent)?;
        if !progress(evidence["purge_progress"].clone())?.inventory_complete { return Err(FileError::Conflict); }
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase='source_started' WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND item_json=$4 AND phase='planned' AND accepted_sequence=$5",
            &[&intent.actor_binding, &intent.operation_id, &ordinal, &serde_json::to_value(item).map_err(|_| FileError::StorageIntegrity)?, &sequence(intent)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn record_directory_purge_removal(&self, intent: &StoredIntent, ordinal: i32,
        item: &PurgeInventoryItem, remaining: Option<StoredSnapshot>) -> Result<(), FileError> {
        self.record_purge_entry(intent, ordinal, item, "source_purged", None, remaining)
    }
    pub(super) fn record_directory_purge_refusal(&self, intent: &StoredIntent, ordinal: i32,
        item: &PurgeInventoryItem, reason: LocalFileRecyclePurgeReason, remaining: StoredSnapshot) -> Result<(), FileError> {
        self.record_purge_entry(intent, ordinal, item, "refused", Some(reason), Some(remaining))
    }
    fn record_purge_entry(&self, intent: &StoredIntent, ordinal: i32, item: &PurgeInventoryItem,
        phase: &str, reason: Option<LocalFileRecyclePurgeReason>, remaining: Option<StoredSnapshot>) -> Result<(), FileError> {
        let mut client = self.client()?;
        let mut tx = client.transaction().map_err(db)?;
        let evidence = live_effect(&mut tx, intent)?;
        let mut next = progress(evidence["purge_progress"].clone())?;
        if !next.inventory_complete || !matches!(phase, "source_purged" | "refused") { return Err(FileError::EffectUncertain); }
        if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase=$5,evidence_json=$6 WHERE actor_binding=$1 AND operation_id=$2 AND ordinal=$3 AND item_json=$4 AND phase='source_started' AND accepted_sequence=$7",
            &[&intent.actor_binding, &intent.operation_id, &ordinal, &serde_json::to_value(item).map_err(|_| FileError::StorageIntegrity)?,
                &phase, &json!({"native_known":true,"remaining_root":remaining,"refusal":reason}), &sequence(intent)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
        if phase == "source_purged" { next.removed = next.removed.checked_add(1).ok_or(FileError::StorageIntegrity)?; }
        update_progress(&mut tx, intent, &evidence, &next)?;
        tx.commit().map_err(|_| FileError::EffectUncertain)
    }

    pub(super) fn reject_directory_purge(&self, intent: &StoredIntent, plan: &DirectoryPurgePlan,
        reason: LocalFileRecyclePurgeReason, cancelled: bool, remaining: Option<StoredSnapshot>, _now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.with_effect_transaction(|tx| {
            root_lock(tx, &plan.source.root_id)?;
            let evidence = live_effect(tx, intent)?;
            let progress = progress(evidence["purge_progress"].clone())?;
            if progress.removed != 0 || progress.inventory_complete { return Err(FileError::EffectUncertain); }
            if tx.execute("UPDATE yichen_local_files.entity_anchors a SET state='recycled' FROM yichen_local_files.directory_effect_items i WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.evidence_json->'metadata_only'='true'::jsonb AND i.phase='source_started' AND a.anchor_id=i.item_json->>'anchor_id' AND to_jsonb(a)=jsonb_set(i.item_json,'{state}','\"moving\"'::jsonb)",
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)? != plan.metadata_count as u64 { return Err(FileError::EffectUncertain); }
            if tx.execute("UPDATE yichen_local_files.directory_effect_items SET phase='refused' WHERE actor_binding=$1 AND operation_id=$2 AND phase IN ('planned','source_started')",
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)? != (plan.metadata_count as u64 + progress.manifested) {
                return Err(FileError::EffectUncertain);
            }
            if tx.execute("UPDATE yichen_local_files.directory_effects SET phase='ready' WHERE actor_binding=$1 AND operation_id=$2 AND phase='planning' AND manifest_json=$3",
                &[&intent.actor_binding, &intent.operation_id, &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
            let outcome = if cancelled {
                let remaining = remaining.ok_or(FileError::EffectUncertain)?;
                if remaining.directory != plan.source.snapshot.directory || remaining.identity != plan.source.snapshot.identity
                    || remaining.creation_time != plan.source.snapshot.creation_time { return Err(FileError::EffectUncertain); }
                LocalFileRecyclePurgeOutcome::Cancelled { removed: 0, manifested: progress.manifested,
                    remaining_revision: object_revision(remaining) }
            } else { LocalFileRecyclePurgeOutcome::Rejected { reason } };
            let failure = match reason {
                LocalFileRecyclePurgeReason::NotFound => LocalFileEffectFailure::NotFound,
                LocalFileRecyclePurgeReason::VersionChanged => LocalFileEffectFailure::Conflict,
                LocalFileRecyclePurgeReason::Denied | LocalFileRecyclePurgeReason::ReadOnly => LocalFileEffectFailure::Denied,
                _ => LocalFileEffectFailure::Unavailable,
            };
            let receipt = LocalFileEffectReceipt { operation_id: intent.operation_id.clone(), state: LocalFileEffectState::Rejected,
                accepted_sequence: intent.accepted_sequence, failure: Some(failure), entry: None, recycle_id: None };
            let mut terminal = evidence; terminal["purge_outcome"] = serde_json::to_value(outcome).map_err(|_| FileError::StorageIntegrity)?;
            terminal["remaining_root"] = serde_json::to_value(remaining).map_err(|_| FileError::StorageIntegrity)?;
            Self::finish(tx, intent, &receipt, &terminal)?;
            Ok(receipt)
        })
    }

    pub(super) fn finish_directory_purge(&self, intent: &StoredIntent, plan: &DirectoryPurgePlan,
        remaining: Option<StoredSnapshot>, mut outcome: LocalFileRecyclePurgeOutcome, _now: u64)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.with_effect_transaction(|tx| {
            root_lock(tx, &plan.source.root_id)?;
            let root = Self::load_root(tx, &plan.source.root_id)?;
            qualify_writable_root(&root).map_err(|_| FileError::EffectUncertain)?;
            if root.security_generation != plan.source.generation { return Err(FileError::EffectUncertain); }
            let evidence = live_effect(tx, intent)?;
            let progress = progress(evidence["purge_progress"].clone())?;
            if !progress.inventory_complete { return Err(FileError::EffectUncertain); }
            validate_terminal(&progress, &outcome, remaining)?;
            let counts = tx.query_one("SELECT count(*),count(*) FILTER(WHERE phase='source_purged'),count(*) FILTER(WHERE phase='source_started'),bool_or(jsonb_array_length(item_json->'relative')=0 AND phase='source_purged' AND evidence_json->'remaining_root'='null'::jsonb) FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND item_json->>'kind'='purge_entry'",
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
            if u64::try_from(counts.get::<_, i64>(0)).ok() != Some(progress.manifested)
                || u64::try_from(counts.get::<_, i64>(1)).ok() != Some(progress.removed)
                || counts.get::<_, i64>(2) != 0 || (remaining.is_none() && counts.get::<_, Option<bool>>(3) != Some(true)) {
                return Err(FileError::EffectUncertain);
            }
            let complete = remaining.is_none();
            if tx.execute(r#"UPDATE yichen_local_files.entity_anchors a SET state=CASE
              WHEN EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items n
               WHERE n.actor_binding=i.actor_binding AND n.operation_id=i.operation_id
                AND n.item_json->>'kind'='purge_entry' AND n.phase='source_purged'
                AND n.evidence_json->'native_known'='true'::jsonb
                AND n.item_json#>'{snapshot,identity}'=i.item_json#>'{binding_json,identity}'
                AND n.item_json#>'{snapshot,creation_time}'=i.item_json#>'{binding_json,creation_time}') THEN 'purged'
              WHEN $3 THEN 'quarantined' ELSE 'recycled' END
              FROM yichen_local_files.directory_effect_items i
              WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.phase='source_started'
               AND i.evidence_json->'metadata_only'='true'::jsonb
               AND a.anchor_id=i.item_json->>'anchor_id'
               AND to_jsonb(a)=jsonb_set(i.item_json,'{state}','"moving"'::jsonb)"#,
                &[&intent.actor_binding, &intent.operation_id, &complete]).map_err(db)? != plan.metadata_count as u64 {
                return Err(FileError::EffectUncertain);
            }
            let source = tx.query_one("SELECT i.item_json,to_jsonb(a) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.evidence_json->'metadata_only'='true'::jsonb AND a.anchor_id=$3",
                &[&intent.actor_binding, &intent.operation_id, &plan.source_anchor]).map_err(db)?;
            let before: Value = source.get(0); let current: Value = source.get(1);
            let revision = before["location_revision"].as_i64().and_then(|value| value.checked_add(1)).ok_or(FileError::EffectUncertain)?;
            let mut location = before["location_json"].clone();
            if let Some(snapshot) = remaining {
                if snapshot.directory != plan.source.snapshot.directory || snapshot.identity != plan.source.snapshot.identity
                    || snapshot.creation_time != plan.source.snapshot.creation_time || current["state"] != "recycled" {
                    return Err(FileError::EffectUncertain);
                }
                let mut entry = plan.source.clone(); entry.snapshot = snapshot;
                location = super::super::storage::location_with_entry(&before, &entry)?;
            } else if current["state"] != "purged" { return Err(FileError::EffectUncertain); }
            if tx.execute("UPDATE yichen_local_files.entity_anchors SET location_revision=$2,location_json=$3 WHERE anchor_id=$1 AND to_jsonb(entity_anchors)=$4",
                &[&plan.source_anchor, &revision, &location, &current]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
            if tx.execute("UPDATE yichen_local_files.directory_effect_items i SET phase=CASE a.state WHEN 'purged' THEN 'source_purged' WHEN 'recycled' THEN 'source_recycled' ELSE 'reconcile_required' END FROM yichen_local_files.entity_anchors a WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.evidence_json->'metadata_only'='true'::jsonb AND i.phase='source_started' AND a.anchor_id=i.item_json->>'anchor_id'",
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)? != plan.metadata_count as u64 { return Err(FileError::EffectUncertain); }
            tx.execute("INSERT INTO yichen_local_files.entity_quarantines(anchor_id,actor_binding,operation_id,evidence_json) SELECT a.anchor_id,$1,$2,jsonb_build_object('reason','outside_explicit_purge_manifest','original_metadata',i.item_json) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' WHERE i.actor_binding=$1 AND i.operation_id=$2 AND i.evidence_json->'metadata_only'='true'::jsonb AND i.phase='reconcile_required' AND a.state='quarantined'",
                &[&intent.actor_binding, &intent.operation_id]).map_err(db)?;
            if let LocalFileRecyclePurgeOutcome::Completed { quarantined_metadata, .. } = &mut outcome {
                *quarantined_metadata = u64::try_from(tx.query_one("SELECT count(*) FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND evidence_json->'metadata_only'='true'::jsonb AND phase='reconcile_required'",
                    &[&intent.actor_binding, &intent.operation_id]).map_err(db)?.get::<_, i64>(0)).map_err(|_| FileError::StorageIntegrity)?;
            }
            let phase = if complete { "applied" } else { "partial" };
            if tx.execute("UPDATE yichen_local_files.directory_effects SET phase=$3 WHERE actor_binding=$1 AND operation_id=$2 AND phase='committing' AND manifest_json=$4",
                &[&intent.actor_binding, &intent.operation_id, &phase, &serde_json::to_value(plan).map_err(|_| FileError::StorageIntegrity)?]).map_err(db)? != 1 { return Err(FileError::EffectUncertain); }
            let mut terminal = evidence;
            terminal["purge_outcome"] = serde_json::to_value(outcome).map_err(|_| FileError::StorageIntegrity)?;
            terminal["remaining_root"] = serde_json::to_value(remaining).map_err(|_| FileError::StorageIntegrity)?;
            let receipt = LocalFileEffectReceipt { operation_id: intent.operation_id.clone(), state: LocalFileEffectState::Applied,
                accepted_sequence: intent.accepted_sequence, failure: None, entry: None, recycle_id: None };
            Self::finish(tx, intent, &receipt, &terminal)?;
            Ok(receipt)
        })
    }
}

fn next_inventory_in_tx<C: GenericClient>(client: &mut C, intent: &StoredIntent) -> Result<bool, FileError> {
    Ok(client.query_one("SELECT EXISTS(SELECT 1 FROM yichen_local_files.directory_effect_items WHERE actor_binding=$1 AND operation_id=$2 AND item_json->>'kind'='purge_entry' AND phase='planned' AND evidence_json->'inventory_complete'='false'::jsonb AND item_json#>'{snapshot,directory}'='true'::jsonb AND COALESCE((item_json#>>'{relative,-1,reparse_tag}')::bigint,0)=0 AND ((item_json#>>'{snapshot,attributes}')::bigint & $3)=0)",
        &[&intent.actor_binding, &intent.operation_id, &NON_INVENTORY_ATTRIBUTES]).map_err(db)?.get(0))
}

pub(super) fn validate_terminal(progress: &LocalFileRecyclePurgeProgress, outcome: &LocalFileRecyclePurgeOutcome,
    remaining: Option<StoredSnapshot>) -> Result<(), FileError> {
    let valid = match (outcome, remaining) {
        (LocalFileRecyclePurgeOutcome::Completed { removed, .. }, None) => *removed == progress.removed && *removed == progress.manifested,
        (LocalFileRecyclePurgeOutcome::Partial { removed, manifested, remaining_revision, .. }
            | LocalFileRecyclePurgeOutcome::Cancelled { removed, manifested, remaining_revision }, Some(snapshot)) =>
            *removed == progress.removed && *manifested == progress.manifested && *removed < *manifested
                && *remaining_revision == object_revision(snapshot),
        _ => false,
    };
    if !valid { return Err(FileError::EffectUncertain); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn network_purge_inventory_requires_v2_tagged_id64_and_same_profile_ancestry() {
        let snapshot = StoredSnapshot { identity: StoredIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 },
            directory: false, length: 8, creation_time: 1, last_write_time: 2, change_time: 3, attributes: 0x20 };
        let item = PurgeInventoryItem { version: 2, kind: "purge_entry".into(),
            relative: vec![PurgeEntry { name: "owned.bin".encode_utf16().collect(), snapshot, reparse_tag: 0 }], snapshot };
        let value = serde_json::to_value(&item).unwrap();
        assert_eq!(inventory(value.clone()).unwrap().snapshot.identity, snapshot.identity);
        let mut invalid = value.clone(); invalid["version"] = json!(1);
        assert!(matches!(inventory(invalid), Err(FileError::StorageIntegrity)));
        let mut invalid = value.clone();
        invalid["relative"][0]["snapshot"]["identity"] = json!(StoredIdentity::WindowsFileId128 { volume: 7, file_id: [9; 16] });
        assert!(matches!(inventory(invalid), Err(FileError::StorageIntegrity)));
        let mut invalid = value; invalid["relative"][0]["snapshot"]["creation_time"] = json!(0);
        assert!(matches!(inventory(invalid), Err(FileError::StorageIntegrity)));
    }
}
