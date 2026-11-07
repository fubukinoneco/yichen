use super::*;

// App-generated recycle IDs are ASCII, whereas operational names remain UTF-16.
pub(in crate::domain::recycle) const CURRENT_PRIVATE_TOKEN: &str = "(CASE WHEN a.directory THEN a.location_json#>'{entry,path,1,name}' ELSE a.location_json#>'{path,1,name}' END)=(SELECT jsonb_agg(ascii(character)) FROM regexp_split_to_table(d.manifest_json->>'recycle_id','') AS token(character))";

pub(in crate::domain::recycle) const PARTIAL_PROOF_JOIN: &str = r#"
LEFT JOIN LATERAL (
 SELECT jsonb_build_object('manifest',pd.manifest_json,'manifest_digest',pd.manifest_digest,
  'actor',pe.actor_binding,'operation',pe.operation_id,'request_digest',pe.request_digest,
  'intent',pe.intent_json,'receipt',pe.receipt_json,'sequence',pq.sequence,
  'evidence',pe.evidence_json,'source_before',pi.item_json) AS proof
 FROM yichen_local_files.directory_effects pd
 JOIN yichen_local_files.effects pe USING(actor_binding,operation_id)
 JOIN yichen_local_files.effect_queue pq USING(actor_binding,operation_id)
 JOIN yichen_local_files.directory_effect_items pi USING(actor_binding,operation_id)
 WHERE pd.manifest_json->>'kind'='directory_recycle_purge' AND pd.phase='partial'
  AND pe.state='applied' AND pe.receipt_json IS NOT NULL
  AND pd.manifest_json->>'recycled_actor'=e.actor_binding
  AND pd.manifest_json->>'recycled_operation'=e.operation_id
  AND pd.manifest_json->>'recycled_manifest_digest'=d.manifest_digest
  AND pi.item_json->>'anchor_id'=a.anchor_id AND pi.phase='source_recycled'
  AND pi.evidence_json->'metadata_only'='true'::jsonb
  AND a.location_revision=(pi.item_json->>'location_revision')::bigint+1
 ORDER BY pq.sequence DESC LIMIT 1
) pp ON true
"#;

pub(in crate::domain::recycle) fn current_recycled_source(original: &DirectoryRecyclePlan, original_actor: &str,
    original_operation: &str, original_digest: &str, original_snapshot: StoredSnapshot, source_row: &Value,
    proof: Option<Value>) -> Result<BoundEntry, FileError> {
    let Some(proof) = proof else {
        let entry = recycled_entry(original, original_snapshot)?;
        if super::super::storage::row_entry(source_row) != &serde_json::to_value(&entry).map_err(|_| FileError::StorageIntegrity)? {
            return Err(FileError::StorageIntegrity);
        }
        return Ok(entry);
    };
    let plan = storage::decode_purge(proof["manifest"].clone(), proof["manifest_digest"].as_str().ok_or(FileError::StorageIntegrity)?)?;
    let actor = proof["actor"].as_str().filter(|actor| valid_key(actor)).ok_or(FileError::StorageIntegrity)?;
    let operation = proof["operation"].as_str().ok_or(FileError::StorageIntegrity)?;
    validate_operation(operation).map_err(|_| FileError::StorageIntegrity)?;
    let sequence = proof["sequence"].as_u64().filter(|value| *value > 0 && *value <= i64::MAX as u64).ok_or(FileError::StorageIntegrity)?;
    let receipt: LocalFileEffectReceipt = serde_json::from_value(proof["receipt"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    let progress: LocalFileRecyclePurgeProgress = serde_json::from_value(proof["evidence"]["purge_progress"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    let outcome: LocalFileRecyclePurgeOutcome = serde_json::from_value(proof["evidence"]["purge_outcome"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    let remaining: StoredSnapshot = serde_json::from_value(proof["evidence"]["remaining_root"].clone()).map_err(|_| FileError::StorageIntegrity)?;
    let request = LocalFileRecyclePurgeRequest { operation_id: operation.into(), recycle_id: plan.recycle_id.clone(),
        expected_revision: object_revision(plan.source.snapshot) };
    let request_digest = hex(&Sha256::digest(serde_json::to_vec(&request).map_err(|_| FileError::StorageIntegrity)?));
    let source_before = &proof["source_before"];
    if !valid_key(actor) || receipt.operation_id != operation || receipt.state != LocalFileEffectState::Applied
        || receipt.accepted_sequence != Some(sequence) || receipt.failure.is_some() || receipt.entry.is_some() || receipt.recycle_id.is_some()
        || proof["request_digest"] != request_digest || proof["intent"] != json!({"kind":"directory_recycle_purge",
            "source":plan.source,"recycle_id":plan.recycle_id,"recycled_actor":plan.recycled_actor,
            "recycled_operation":plan.recycled_operation,"recycled_manifest_digest":plan.recycled_manifest_digest})
        || proof["evidence"]["directory_purge"] != proof["manifest"]
        || plan.recycled_actor != original_actor || plan.recycled_operation != original_operation
        || plan.recycled_manifest_digest != original_digest || plan.source_anchor != original.source_anchor
        || plan.private != original.private || plan.recycle_id != original.recycle_id
        || plan.source.snapshot.identity != original_snapshot.identity || plan.source.snapshot.creation_time != original_snapshot.creation_time
        || remaining.directory != original_snapshot.directory || remaining.attributes & 0x400 != 0
        || remaining.identity != original_snapshot.identity || remaining.creation_time != original_snapshot.creation_time
        || !progress.inventory_complete || progress.removed >= progress.manifested
        || source_before["anchor_id"] != original.source_anchor || source_before["state"] != "recycled"
        || source_before["binding_json"]["identity"] != json!(original_snapshot.identity)
        || source_before["binding_json"]["creation_time"] != original_snapshot.creation_time
        || !source_before["pending_catalog_actor"].is_null() || !source_before["pending_catalog_operation"].is_null()
        || (source_before["permission_binding_version"] == 1 && source_before["permission_retired_at"].is_null()) {
        return Err(FileError::StorageIntegrity);
    }
    let valid_outcome = match outcome {
        LocalFileRecyclePurgeOutcome::Partial { removed, manifested, remaining_revision, .. }
            | LocalFileRecyclePurgeOutcome::Cancelled { removed, manifested, remaining_revision } =>
            removed == progress.removed && manifested == progress.manifested && remaining_revision == object_revision(remaining),
        _ => false,
    };
    if !valid_outcome { return Err(FileError::StorageIntegrity); }
    let mut before_entry: BoundEntry = serde_json::from_value(super::super::storage::row_entry(source_before).clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    before_entry.snapshot = plan.source.snapshot;
    if before_entry != plan.source { return Err(FileError::StorageIntegrity); }
    let mut current = source_before.clone();
    let revision = source_before["location_revision"].as_i64().filter(|value| *value > 0)
        .and_then(|value| value.checked_add(1)).ok_or(FileError::StorageIntegrity)?;
    let mut entry = plan.source; entry.snapshot = remaining;
    current["location_revision"] = json!(revision);
    current["location_json"] = super::super::storage::location_with_entry(source_before, &entry)?;
    if &current != source_row { return Err(FileError::StorageIntegrity); }
    Ok(entry)
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
