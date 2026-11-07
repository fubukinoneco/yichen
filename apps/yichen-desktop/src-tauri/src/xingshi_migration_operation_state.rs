use serde_json::Value;

use crate::xingshi_migration_admission::MigrationOperationPhase;

// Target preparation is persisted inside the original drafting state rather
// than as a new workflow-ledger schema phase. UI and disclosure share this view.
pub(super) fn phase(kind: &str, physical_phase: &str, state: &Value) -> Result<MigrationOperationPhase, &'static str> {
    let phase = match physical_phase {
        "registered" => MigrationOperationPhase::Registered,
        "drafting" => MigrationOperationPhase::Drafting,
        "sealing" => MigrationOperationPhase::Sealing,
        "exported" => MigrationOperationPhase::Exported,
        "uncertain" => MigrationOperationPhase::Uncertain,
        "failed" => MigrationOperationPhase::Failed,
        _ => return Err("xingshi.migration.stage_changed"),
    };
    if !matches!(kind, "import" | "export") || !state.is_object() {
        return Err("xingshi.migration.state_invalid");
    }
    let imported = &state["imported"];
    if imported.is_null() { return Ok(phase); }
    if !imported.is_object() || kind != "import" { return Err("xingshi.migration.state_invalid"); }
    let candidate = &imported["candidate"];
    if candidate.is_null() { return Ok(phase); }
    if !candidate.is_object() { return Err("xingshi.migration.state_invalid"); }
    match phase {
        MigrationOperationPhase::Drafting => Ok(MigrationOperationPhase::AwaitingConfirmation),
        MigrationOperationPhase::Uncertain | MigrationOperationPhase::Failed => Ok(phase),
        _ => Err("xingshi.migration.state_invalid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn original_candidate_state_contract_shrinks_drafting_and_rejects_contradictions() {
        let prepared = json!({"imported":{"candidate":{}}});
        assert!(phase("import", "drafting", &prepared).unwrap() == MigrationOperationPhase::AwaitingConfirmation);
        assert!(phase("import", "drafting", &json!({"imported":{"candidate":null}})).unwrap() == MigrationOperationPhase::Drafting);
        for physical in ["registered", "sealing", "exported", "unknown"] {
            assert!(phase("import", physical, &prepared).is_err());
        }
        assert!(phase("export", "drafting", &prepared).is_err());
        assert!(phase("import", "drafting", &json!({"imported":{"candidate":"unknown"}})).is_err());
        for physical in ["uncertain", "failed"] {
            assert!(!phase("import", physical, &prepared).unwrap().permits_tool(true));
        }
    }
}
