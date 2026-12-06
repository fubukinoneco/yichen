use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    MigrationCaptureBudget, MigrationExportReceipt, MigrationLedgerArtifact, MigrationLedgerOperation,
    PostgresXingshiMigrationCapture, PostgresXingshiMigrationStore, xingshi_migration_migration_set,
};

struct Cluster(PostgresProcessManager);
impl Drop for Cluster {
    fn drop(&mut self) { self.0.stop(StopReason::ApplicationShutdown).expect("stop isolated migration cluster"); }
}

struct ConcurrentWriter {
    bytes: Vec<u8>,
    start: Option<mpsc::Sender<()>>,
    done: mpsc::Receiver<()>,
}
impl Write for ConcurrentWriter {
    fn write(&mut self, chunk: &[u8]) -> io::Result<usize> {
        if let Some(start) = self.start.take() {
            start.send(()).unwrap();
            self.done.recv_timeout(Duration::from_secs(5)).expect("ordinary source transaction continues while capture is open");
        }
        self.bytes.extend_from_slice(chunk);
        Ok(chunk.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; only a newly isolated synthetic cluster is created"]
fn migration_owner_and_mvcc_capture_keep_custom_rows_scope_and_exact_export_receipt() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/i2-migration-validation")
        .join(format!("postgres-owner-{}-{now}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let credential = BootstrapCredential::from_secret("6".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, root.join("cluster")).unwrap().initialize(&credential).unwrap();
    let mut cluster = Cluster(PostgresProcessManager::new(&runtime, root.join("cluster"), credential).unwrap());
    cluster.0.start().unwrap();
    let catalog = cluster.0.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new("6".repeat(32)).unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog.apply_migrations(&target, &xingshi_migration_migration_set().unwrap()).unwrap();
    let mut ordinary = catalog.connect(&target).unwrap();
    ordinary.batch_execute("CREATE SCHEMA yichen_xingshi;
        CREATE TABLE yichen_xingshi.custom_cognitive_chain
          (workspace_id text NOT NULL,id integer PRIMARY KEY,unknown_field jsonb,generation integer NOT NULL CHECK(generation>0));
        INSERT INTO yichen_xingshi.custom_cognitive_chain
          SELECT 'selected-workspace',item,jsonb_build_object('custom_extension',repeat('x',8192)),1 FROM generate_series(1,128) item;
        INSERT INTO yichen_xingshi.custom_cognitive_chain VALUES('other-workspace',129,'{\"private_other\":true}',1);
        CREATE TABLE yichen_xingshi.organizer_write_leases(workspace_id text,lease_id text,holder_id text,custom_control_field text);
        INSERT INTO yichen_xingshi.organizer_write_leases VALUES('selected-workspace','old-live-lease-never-a-new-grant','source-holder','modded-cognitive-evidence-retained');
        CREATE TABLE yichen_xingshi.formal_source_bindings(workspace_id text,receipt_json jsonb);
        INSERT INTO yichen_xingshi.formal_source_bindings VALUES('selected-workspace','{\"historical_cognitive_anchor\":true}');").unwrap();
    let capture = PostgresXingshiMigrationCapture::new(catalog.connect(&target).unwrap(), "selected-workspace".to_owned()).unwrap();
    let sources = capture.catalog().unwrap();
    let custom = sources.iter().find(|source| source.relation_name == "custom_cognitive_chain").unwrap().clone();
    assert_eq!(custom.capture_policy, "rows");
    assert!(custom.schema["columns"].as_array().unwrap().iter().any(|column| column["name"] == "unknown_field"));
    let control = sources.iter().find(|source| source.relation_name == "organizer_write_leases").unwrap();
    assert_eq!(control.capture_policy, "custom_control_rows");
    assert_eq!(sources.iter().find(|source| source.relation_name == "formal_source_bindings").unwrap().capture_policy, "rows");
    let (start_tx, start_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        start_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        ordinary.execute("UPDATE yichen_xingshi.custom_cognitive_chain SET generation=2 WHERE workspace_id='selected-workspace'", &[]).unwrap();
        done_tx.send(()).unwrap();
        ordinary
    });
    let mut output = ConcurrentWriter { bytes: Vec::new(), start: Some(start_tx), done: done_rx };
    let receipt = capture.capture(&custom, &mut output, MigrationCaptureBudget { maximum_bytes: 4_194_304, deadline: Duration::from_secs(10) }, now, &mut || Ok(())).unwrap();
    let mut ordinary = writer.join().unwrap();
    assert_eq!(receipt.rows, 128);
    assert!(!receipt.cross_store_atomic);
    let text = String::from_utf8(output.bytes).unwrap();
    assert!(text.contains("unknown_field") && text.contains("custom_extension"));
    assert!(text.contains("\"\"generation\"\":1") && !text.contains("\"\"generation\"\":2"));
    assert!(!text.contains("private_other"));
    assert_eq!(ordinary.query_one("SELECT count(*) FROM yichen_xingshi.custom_cognitive_chain WHERE generation=2", &[]).unwrap().get::<_, i64>(0), 128);
    let mut metadata = Vec::new();
    let control_receipt = capture.capture(control, &mut metadata, MigrationCaptureBudget { maximum_bytes: 65_536, deadline: Duration::from_secs(5) }, now, &mut || Ok(())).unwrap();
    assert_eq!(control_receipt.rows, 1);
    let metadata = String::from_utf8(metadata).unwrap();
    assert!(metadata.contains("custom_control_field") && metadata.contains("modded-cognitive-evidence-retained"));
    assert!(!metadata.contains("old-live-lease-never-a-new-grant") && !metadata.contains("source-holder"));
    let deadline = Instant::now();
    assert_eq!(capture.capture(&custom, &mut Vec::new(), MigrationCaptureBudget { maximum_bytes: 1024, deadline: Duration::from_secs(2) }, now, &mut || Ok(())).unwrap_err(), "xingshi.migration.capture_budget_exceeded");
    assert!(deadline.elapsed() < Duration::from_secs(5));

    let ledger = PostgresXingshiMigrationStore::new(catalog.connect(&target).unwrap());
    let operation = MigrationLedgerOperation {
        operation_id: "a".repeat(64), workspace_id: "selected-workspace".to_owned(), owner_id: "actual-native-owner".to_owned(),
        principal_id: "actual-native-principal".to_owned(), device_id: "actual-native-device".to_owned(), click_key: "stable-click".to_owned(),
        captured_scope_sha256: "b".repeat(64), request: json!({"operation_id": "a".repeat(64)}), phase: "registered".to_owned(), revision: 1,
        run_id: None, state: json!({}), error_code: None, created_at_unix_ms: now, expires_at_unix_ms: now + 60_000, updated_at_unix_ms: now,
    };
    assert_eq!(ledger.reserve(&operation).unwrap(), operation);
    let drafting = ledger.advance(&operation.operation_id, &operation.captured_scope_sha256, 1, "drafting", Some("native-bound-run"), &json!({}), now).unwrap();
    assert_eq!(ledger.advance(&operation.operation_id, &"c".repeat(64), drafting, "sealing", Some("native-bound-run"), &json!({}), now), Err("xingshi.migration.stage_changed"));
    let mut artifact = MigrationLedgerArtifact {
        operation_id: operation.operation_id.clone(), artifact_id: "d".repeat(64), role: "encrypted_package".to_owned(),
        entity: json!({"creation_intent": true,"generated_leaf": format!("{}.work", "d".repeat(64)),"maximum_bytes":128}),
        descriptor: json!({}), status: "pending".to_owned(), bytes: 0, sha256: None,
    };
    ledger.record_artifact(&operation.captured_scope_sha256, &artifact).unwrap();
    artifact.entity = json!({"volume":123,"file_id":"e".repeat(32)});
    ledger.bind_artifact_entity(&operation.captured_scope_sha256, &operation.operation_id, &artifact.artifact_id, &artifact.role, &artifact.entity).unwrap();
    artifact.status = "sealed".to_owned(); artifact.bytes = 128; artifact.sha256 = Some("f".repeat(64));
    ledger.seal_artifact(&operation.captured_scope_sha256, &artifact).unwrap();
    let inventory = "1".repeat(64);
    let sealing = ledger.advance(&operation.operation_id, &operation.captured_scope_sha256, drafting, "sealing", Some("native-bound-run"), &json!({"inventory_sha256":inventory}), now).unwrap();
    let completion = MigrationExportReceipt {
        schema_version:1, operation_id:operation.operation_id.clone(), package_id:"2".repeat(64), artifact_id:artifact.artifact_id.clone(),
        captured_scope_sha256:operation.captured_scope_sha256.clone(), inventory_sha256:inventory, encrypted_sha256:"f".repeat(64),
        archive_bytes:64, encrypted_bytes:128, created_at_unix_ms:now,
    };
    ledger.publish_export(sealing, &completion).unwrap();
    // A caller that lost the response looks up the one original durable receipt.
    assert_eq!(ledger.export_receipt(&operation.operation_id).unwrap(), Some(completion.clone()));
    assert_eq!(ledger.publish_export(sealing, &completion), Err("xingshi.migration.stage_changed"));
    assert_eq!(ordinary.query_one("SELECT count(*) FROM yichen_xingshi_migration.export_receipts", &[]).unwrap().get::<_, i64>(0), 1);
    assert!(ledger.operation(&operation.operation_id, &operation.workspace_id, "other-owner", &operation.principal_id, &operation.device_id).unwrap().is_none());
    ledger.record_cleanup(&operation.operation_id, &artifact.artifact_id, &artifact.entity, true).unwrap();
    ledger.record_cleanup(&operation.operation_id, &artifact.artifact_id, &artifact.entity, true).unwrap();
    assert_eq!(ledger.record_cleanup(&operation.operation_id, &artifact.artifact_id, &json!({"volume":123,"file_id":"0".repeat(32)}), true), Err("xingshi.migration.cleanup_receipt_unresolved"));
}
