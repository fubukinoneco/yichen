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
