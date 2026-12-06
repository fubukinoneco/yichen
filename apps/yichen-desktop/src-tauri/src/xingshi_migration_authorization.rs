use serde_json::{Map, Value};
use yichen_xingshi_runtime::MigrationLedgerOperation;

use crate::xingshi_migration_admission::{MigrationOperationPhase, MigrationTaskRequest, RegisteredMigrationOperation};

const NATIVE_DEFINITION_OPERATIONS: [&str; 8] = [
    "xingshi.migration.prepare_memory", "xingshi.migration.source_catalog",
    "xingshi.migration.read_material", "xingshi.migration.capture_source",
    "xingshi.migration.write_material", "xingshi.migration.write_guide",
    "xingshi.migration.seal_export", "xingshi.migration.status",
];

pub(super) enum AuthorizationRequest<'a> {
    Scalar(&'a str),
    DefinitionSet(Vec<&'a str>),
}

pub(super) fn parse(object: &Map<String, Value>) -> Result<AuthorizationRequest<'_>, &'static str> {
    if object.len() != 2 || !object.contains_key("operation_id") {
        return Err("xingshi.migration.request_invalid");
    }
    if let Some(value) = object.get("requested_operation") {
        let requested = value.as_str().filter(|text| !text.is_empty() && text.len() <= 96)
            .ok_or("xingshi.migration.request_invalid")?;
        return if NATIVE_DEFINITION_OPERATIONS.contains(&requested) {
            Ok(AuthorizationRequest::Scalar(requested))
        } else { Err("xingshi.migration.operation_unknown") };
    }
    let values = object.get("requested_operations").and_then(Value::as_array)
        .filter(|values| !values.is_empty() && values.len() <= NATIVE_DEFINITION_OPERATIONS.len())
        .ok_or("xingshi.migration.request_invalid")?;
    let mut requested = Vec::with_capacity(values.len());
    for value in values {
        let name = value.as_str().ok_or("xingshi.migration.request_invalid")?;
        if !NATIVE_DEFINITION_OPERATIONS.contains(&name) { return Err("xingshi.migration.operation_unknown"); }
        if requested.contains(&name) { return Err("xingshi.migration.request_invalid"); }
        requested.push(name);
    }
    Ok(AuthorizationRequest::DefinitionSet(requested))
}

// One durable operation snapshot qualifies only this freeze's requested fixed
// definitions. It is neither a tool grant nor a cache for a subsequent call.
pub(super) fn qualify_snapshot(
    requested: &[&str], persisted: &MigrationLedgerOperation,
    operation: &RegisteredMigrationOperation, run_id: &str, now_ms: u64,
) -> Result<Vec<String>, &'static str> {
    check_snapshot_binding(persisted, &operation.request, operation.run_id.as_deref(), run_id, now_ms)?;
    let phase = super::operation_state::phase(operation.request.kind, &persisted.phase, &persisted.state)?;
    let allowed = allowed_operations(requested, operation.request.kind, phase)?;
    let live_allowed = allowed_operations(requested, operation.request.kind, operation.phase)?;
    Ok(allowed.into_iter().filter(|name| live_allowed.contains(name)).collect())
}

fn check_snapshot_binding(
    persisted: &MigrationLedgerOperation, request: &MigrationTaskRequest,
    bound_run_id: Option<&str>, run_id: &str, now_ms: u64,
) -> Result<(), &'static str> {
    if persisted.operation_id != request.operation_id
        || persisted.workspace_id != request.workspace_id
        || persisted.owner_id != request.actor_id
        || persisted.captured_scope_sha256 != request.captured_scope_sha256
        || persisted.request != serde_json::to_value(request).map_err(|_| "xingshi.migration.request_invalid")?
        || persisted.created_at_unix_ms != request.created_at_unix_ms
        || persisted.expires_at_unix_ms != request.expires_at_unix_ms
    { return Err("xingshi.migration.request_unbound"); }
    if bound_run_id != Some(run_id) || persisted.run_id.as_deref() != Some(run_id) {
        return Err("xingshi.migration.run_unbound");
    }
    if now_ms < persisted.created_at_unix_ms || now_ms >= persisted.expires_at_unix_ms {
        return Err("xingshi.migration.operation_expired");
    }
    Ok(())
}

fn allowed_operations(requested: &[&str], kind: &str, phase: MigrationOperationPhase) -> Result<Vec<String>, &'static str> {
    if !matches!(kind, "export" | "import") {
        return Err("xingshi.migration.stage_changed");
    }
    Ok(requested.iter().copied().filter(|requested| {
        let phase_allows = *requested == "xingshi.migration.status" || phase.permits_tool(
            matches!(*requested, "xingshi.migration.source_catalog" | "xingshi.migration.read_material"));
        kind_allows_operation(kind, requested) && phase_allows
    }).map(str::to_owned).collect())
}

pub(super) fn kind_allows_operation(kind: &str, requested: &str) -> bool {
    !(kind == "import" && matches!(requested,
        "xingshi.migration.capture_source" | "xingshi.migration.write_guide" | "xingshi.migration.seal_export"))
        && !(kind == "export" && requested == "xingshi.migration.prepare_memory")
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct DefinitionSetObservations {
    requests: std::sync::atomic::AtomicU64,
    operation_reads: std::sync::atomic::AtomicU64,
}

#[cfg(test)]
impl DefinitionSetObservations {
    pub fn request(&self) { self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
    pub fn operation_read(&self) { self.operation_reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
    pub fn snapshot(&self) -> (u64, u64) {
        (self.requests.load(std::sync::atomic::Ordering::Relaxed), self.operation_reads.load(std::sync::atomic::Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_scalar_and_bounded_definition_set_are_mutually_exclusive() {
        for name in NATIVE_DEFINITION_OPERATIONS {
            let value = json!({"operation_id":"a".repeat(64),"requested_operation":name});
            assert!(matches!(parse(value.as_object().unwrap()).unwrap(), AuthorizationRequest::Scalar(retained) if retained == name));
        }
        let value = json!({"operation_id":"a".repeat(64),"requested_operations":NATIVE_DEFINITION_OPERATIONS});
        assert!(matches!(parse(value.as_object().unwrap()).unwrap(), AuthorizationRequest::DefinitionSet(names) if names == NATIVE_DEFINITION_OPERATIONS));
        for invalid in [
            json!({"operation_id":"a"}), json!({"operation_id":"a","requested_operations":[]}),
            json!({"operation_id":"a","requested_operations":vec![NATIVE_DEFINITION_OPERATIONS[0];9]}),
            json!({"operation_id":"a","requested_operations":[NATIVE_DEFINITION_OPERATIONS[0],NATIVE_DEFINITION_OPERATIONS[0]]}),
            json!({"operation_id":"a","requested_operations":["xingshi.migration.capture_chunk"]}),
            json!({"operation_id":"a","requested_operations":[false]}),
            json!({"operation_id":"a","requested_operation":NATIVE_DEFINITION_OPERATIONS[0],"requested_operations":[NATIVE_DEFINITION_OPERATIONS[0]]}),
            json!({"operation_id":"a","requested_operations":[NATIVE_DEFINITION_OPERATIONS[0]],"phase":"drafting"}),
            json!({"operation_id":"a","requested_operation":"xingshi.migration.capture_chunk"}),
        ] { assert!(parse(invalid.as_object().unwrap()).is_err()); }
    }

    #[test]
    fn phase_and_kind_snapshot_return_only_original_allowed_requested_definitions() {
        assert_eq!(allowed_operations(&NATIVE_DEFINITION_OPERATIONS, "export", MigrationOperationPhase::Drafting).unwrap().len(), 7);
        assert_eq!(allowed_operations(&NATIVE_DEFINITION_OPERATIONS, "import", MigrationOperationPhase::Drafting).unwrap().len(), 5);
        for phase in [MigrationOperationPhase::Sealing, MigrationOperationPhase::Exported, MigrationOperationPhase::AwaitingConfirmation,
            MigrationOperationPhase::Importing, MigrationOperationPhase::Completed] {
            assert_eq!(allowed_operations(&NATIVE_DEFINITION_OPERATIONS, "export", phase).unwrap(),
                ["xingshi.migration.source_catalog", "xingshi.migration.read_material", "xingshi.migration.status"]);
        }
        for phase in [MigrationOperationPhase::Registered, MigrationOperationPhase::Failed, MigrationOperationPhase::Uncertain] {
            assert_eq!(allowed_operations(&NATIVE_DEFINITION_OPERATIONS, "import", phase).unwrap(), ["xingshi.migration.status"]);
        }
        assert!(allowed_operations(&NATIVE_DEFINITION_OPERATIONS, "unknown", MigrationOperationPhase::Drafting).is_err());
        assert_eq!(allowed_operations(&["xingshi.migration.seal_export"], "export", MigrationOperationPhase::Completed).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn persistent_snapshot_must_match_original_request_run_scope_and_deadline() {
        let request = MigrationTaskRequest {
            schema_version:1, operation_id:"a".repeat(64), request_id:"b".repeat(32), kind:"import", actor_id:"synthetic-person".into(),
            workspace_id:"synthetic-personal-workspace".into(), captured_scope_sha256:"c".repeat(64), created_at_unix_ms:1000, expires_at_unix_ms:2000,
            budget:crate::xingshi_migration_package::PackageBudget { archive_bytes:8_388_608, material_bytes:4_194_304, materials:64, inventory_bytes:65_536, guide_bytes:65_536 },
        };
        let row = MigrationLedgerOperation {
            operation_id:request.operation_id.clone(), workspace_id:request.workspace_id.clone(), owner_id:request.actor_id.clone(),
            principal_id:"synthetic-principal".into(), device_id:"synthetic-device".into(), click_key:"synthetic-click".into(),
            captured_scope_sha256:request.captured_scope_sha256.clone(), request:serde_json::to_value(&request).unwrap(), phase:"drafting".into(),
            revision:2, run_id:Some("synthetic-run".into()), state:json!({}), error_code:None,
            created_at_unix_ms:1000, expires_at_unix_ms:2000, updated_at_unix_ms:1001,
        };
        assert_eq!(check_snapshot_binding(&row, &request, Some("synthetic-run"), "synthetic-run", 1001), Ok(()));
        for now in [999, 2000] {
            assert_eq!(check_snapshot_binding(&row, &request, Some("synthetic-run"), "synthetic-run", now), Err("xingshi.migration.operation_expired"));
        }
        for bound in [None, Some("foreign-run")] {
            assert_eq!(check_snapshot_binding(&row, &request, bound, "synthetic-run", 1001), Err("xingshi.migration.run_unbound"));
        }
        let mut changed = row.clone(); changed.run_id = None;
        assert_eq!(check_snapshot_binding(&changed, &request, Some("synthetic-run"), "synthetic-run", 1001), Err("xingshi.migration.run_unbound"));
        let mut changed = row.clone(); changed.captured_scope_sha256 = "d".repeat(64);
        assert_eq!(check_snapshot_binding(&changed, &request, Some("synthetic-run"), "synthetic-run", 1001), Err("xingshi.migration.request_unbound"));
        let mut changed = row.clone(); changed.workspace_id = "foreign-personal-workspace".into();
        assert_eq!(check_snapshot_binding(&changed, &request, Some("synthetic-run"), "synthetic-run", 1001), Err("xingshi.migration.request_unbound"));
        for field in ["workspace_id", "captured_scope_sha256", "kind", "operation_id"] {
            let mut changed = row.clone(); changed.request[field] = json!("foreign");
            assert_eq!(check_snapshot_binding(&changed, &request, Some("synthetic-run"), "synthetic-run", 1001), Err("xingshi.migration.request_unbound"));
        }
    }
}
