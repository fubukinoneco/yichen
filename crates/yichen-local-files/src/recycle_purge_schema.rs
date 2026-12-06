//! Typed terminal evidence for explicit owner purge in the existing effect store.
pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.entity_anchors
 DROP CONSTRAINT entity_anchors_state_check;
ALTER TABLE yichen_local_files.entity_anchors
 ADD CONSTRAINT entity_anchors_state_check
 CHECK(state IN ('active','moving','quarantined','recycled','orphaned','purged'));
ALTER TABLE yichen_local_files.directory_effect_items
 DROP CONSTRAINT directory_effect_items_phase_check;
ALTER TABLE yichen_local_files.directory_effect_items
 ADD CONSTRAINT directory_effect_items_phase_check
 CHECK(phase IN ('planned','copy_verified','destination_started','destination_applied',
  'source_started','source_recycled','source_purged','refused','reconcile_required'));
"#;

// Keep the checked depth expression identical in the lookup and its index.
// Invalid depth sorts first so a malformed pending row still fails before I/O.
pub(crate) const PURGE_ORDER_SQL: &str = r#"
CREATE INDEX directory_effect_purge_planned_order
 ON yichen_local_files.directory_effect_items(actor_binding,operation_id,
   (CASE WHEN jsonb_typeof(item_json->'relative')='array'
         THEN jsonb_array_length(item_json->'relative') END) DESC NULLS FIRST,
   ordinal DESC)
 WHERE phase='planned' AND item_json->>'kind'='purge_entry';
"#;

pub(crate) const NEXT_PURGE_ENTRY_SQL: &str = r#"
SELECT ordinal,item_json FROM yichen_local_files.directory_effect_items
 WHERE actor_binding=$1 AND operation_id=$2 AND phase='planned' AND item_json->>'kind'='purge_entry'
 ORDER BY (CASE WHEN jsonb_typeof(item_json->'relative')='array'
                THEN jsonb_array_length(item_json->'relative') END) DESC NULLS FIRST,
          ordinal DESC LIMIT 1
"#;
