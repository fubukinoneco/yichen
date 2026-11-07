//! Known partial results remain terminal facts in the original effect row.
pub(crate) const SQL: &str = r#"
ALTER TABLE yichen_local_files.effects DROP CONSTRAINT effects_state_check;
ALTER TABLE yichen_local_files.effects ADD CONSTRAINT effects_state_check
 CHECK(state IN ('prepared','effect_started','backup_moved','applied','partial',
  'restored','rejected','reconcile_required'));
"#;
