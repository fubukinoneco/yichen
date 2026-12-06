//! Owner-contract fixture only. Real identity/container verification and the
//! no-PG reader are covered by Desktop's independent reference fixture.
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    MigrationCaptureBudget, PostgresXingshiFormalStore, PostgresXingshiMigrationCapture,
    ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX, VerifiedXingshiReferenceRow, XingshiFormalErrorKind,
    XingshiJsonlBackupService, XingshiReferenceRowRestoreProvenance,
    XingshiReferenceRowRestoreRequest, XingshiRowRestoreDisposition, xingshi_formal_migration_set,
};

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates and stops only a fresh isolated synthetic cluster; no model"]
fn reference_row_owner_cas_idempotence_and_known_index_repair() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit owned runtime"))
            .canonicalize()
            .unwrap();
    let root = std::env::temp_dir().join(format!(
        "yichen-reference-owner-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("f".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let catalog = manager.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).unwrap();
    catalog
        .apply_migrations(&target, &xingshi_formal_migration_set().unwrap())
        .unwrap();
    let mut inspect = catalog.connect(&target).unwrap();
    let workspace = "reference-owner-synthetic";
    inspect.execute("INSERT INTO yichen_xingshi.event_records(workspace_id,record_id,summary,occurred_week,source_refs_json,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,'selected','T0 original synthetic content','2026-W42','[\"20261016-010203004+0800-000000001A\"]',1,1,1)",&[&workspace]).unwrap();
    let capture = PostgresXingshiMigrationCapture::new(
        catalog.connect(&target).unwrap(),
        workspace.to_owned(),
    )
    .unwrap();
    let relation = capture
        .catalog()
        .unwrap()
        .into_iter()
        .find(|source| source.relation_name == "event_records")
        .unwrap();
    let mut bytes = Vec::new();
    let capture_receipt = capture
        .capture(
            &relation,
            &mut bytes,
            MigrationCaptureBudget {
                maximum_bytes: 1_048_576,
                deadline: Duration::from_secs(10),
            },
            1,
            &mut || Ok(()),
        )
        .unwrap();
    let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    let header: Value = serde_json::from_slice(&bytes[..split]).unwrap();
    let original:Value=serde_json::from_str(&inspect.query_one("SELECT row_to_json(material)::text FROM yichen_xingshi.event_records AS material WHERE workspace_id=$1 AND record_id='selected'",&[&workspace]).unwrap().get::<_,String>(0)).unwrap();
    let source = XingshiReferenceRowRestoreProvenance {
        package_id: "a".repeat(64),
        inventory_sha256: "b".repeat(64),
        material_id: relation.source_id,
        material_sha256: capture_receipt.sha256,
        captured_at_unix_ms: 1,
        record_index: 0,
    };
    let verified = VerifiedXingshiReferenceRow::from_authenticated_material(
        source.clone(),
        "event_records".to_owned(),
        header.clone(),
        original.clone(),
    )
    .unwrap();
    inspect.execute("UPDATE yichen_xingshi.event_records SET summary='T1 damaged synthetic content',revision=2,updated_at_unix_ms=2 WHERE workspace_id=$1",&[&workspace]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.event_records(workspace_id,record_id,summary,occurred_week,source_refs_json,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,'healthy-new','T2 healthy synthetic content','2026-W42','[\"20261016-010203004+0800-000000001A\"]',1,3,3)",&[&workspace]).unwrap();
    let backup = XingshiJsonlBackupService::new(
        catalog.connect(&target).unwrap(),
        &root.join("registered-backups"),
        "0.1.0",
    )
    .unwrap();
    let target_key = json!({"workspace_id":workspace,"record_id":"selected"});
    let expected = backup
        .row_restore_current(workspace, "event_records", &target_key)
        .unwrap();
    let request = XingshiReferenceRowRestoreRequest {
        restore_attempt_id: "reference-owner-stable-attempt".to_owned(),
        workspace_id: workspace.to_owned(),
        table_name: "event_records".to_owned(),
        target_key: target_key.clone(),
        expected_current: expected,
        source: source.clone(),
        restored_at_unix_ms: 4,
    };
    let restored = backup.restore_reference_row(&request, &verified).unwrap();
    assert_eq!(restored.source_kind, "encrypted_reference");
    assert_eq!(
        restored.receipt.disposition,
        XingshiRowRestoreDisposition::Restored
    );
    let replay = backup.restore_reference_row(&request, &verified).unwrap();
    assert_eq!(
        replay.receipt.disposition,
        XingshiRowRestoreDisposition::Existing
    );
    assert_eq!(
        backup
            .reference_row_restore_status(&request)
            .unwrap()
            .unwrap()
            .receipt
            .restored_row_sha256,
        restored.receipt.restored_row_sha256
    );
    assert_eq!(inspect.query_one("SELECT summary FROM yichen_xingshi.event_records WHERE workspace_id=$1 AND record_id='healthy-new'",&[&workspace]).unwrap().get::<_,String>(0),"T2 healthy synthetic content");
    let mut conflict = request.clone();
    conflict.restore_attempt_id = "reference-owner-conflict".to_owned();
    conflict.expected_current = backup
        .row_restore_current(workspace, "event_records", &target_key)
        .unwrap();
    inspect.execute("UPDATE yichen_xingshi.event_records SET summary='T3 changed after approval',revision=5,updated_at_unix_ms=5 WHERE workspace_id=$1 AND record_id='selected'",&[&workspace]).unwrap();
    assert_eq!(
        backup
            .restore_reference_row(&conflict, &verified)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert!(
        backup
            .reference_row_restore_status(&conflict)
            .unwrap()
            .is_none()
    );
    let mut unknown = original.clone();
    unknown["unknown_old_field"] = json!("never silently discard");
    let unsupported = VerifiedXingshiReferenceRow::from_authenticated_material(
        source,
        "event_records".to_owned(),
        header,
        unknown,
    )
    .unwrap();
    let mut unsupported_request = request.clone();
    unsupported_request.restore_attempt_id = "reference-owner-unsupported".to_owned();
    unsupported_request.expected_current = backup
        .row_restore_current(workspace, "event_records", &target_key)
        .unwrap();
    assert_eq!(
        backup
            .restore_reference_row(&unsupported_request, &unsupported)
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    inspect
        .batch_execute("DROP INDEX yichen_xingshi.xingshi_row_restore_receipts_workspace_idx")
        .unwrap();
    let absent = store
        .inspect_known_repair_structure(ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX)
        .unwrap();
    assert_eq!(absent["present"], false);
    let repaired = store
        .repair_known_structure(
            ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX,
            absent["inspection_sha256"].as_str().unwrap(),
        )
        .unwrap();
    assert_eq!(repaired["owner_readback"]["compatible"], true);
    assert_eq!(
        store
            .repair_known_structure(
                ROW_RESTORE_RECEIPTS_WORKSPACE_INDEX,
                absent["inspection_sha256"].as_str().unwrap()
            )
            .unwrap_err()
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert!(
        store
            .inspect_known_repair_structure("arbitrary-table")
            .is_err()
    );
    drop(store);
    drop(backup);
    drop(capture);
    drop(inspect);
    drop(catalog);
    manager.stop(StopReason::UserRequest).unwrap();
    assert!(!cluster.join("postmaster.pid").exists());
    println!("fresh synthetic owner fixture retained: {}", root.display());
}
