use super::*;
use serde_json::{Value, json};

fn unique_test_id() -> String {
    sha256_bytes(format!("{}:{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()).as_bytes())
}

#[cfg(windows)]
#[test]
#[ignore = "worker of stopped_knowledge_survives_native_data_only_materialization"]
fn maintenance_cold_knowledge_owner() {
    use std::io::Read;
    use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, MigrationSet,
        PostgresClusterInitializer, PostgresProcessManager, PostgresRuntimeErrorKind, WorkspaceDatabaseKey};
    const WORKSPACE: &str = "cold-knowledge-fixture";
    const OLD: &str = "Original V6 content before upgrade";
    const NEW: &str = "Changed V8 content preserved separately";

    let root = std::env::current_dir().unwrap().canonicalize().unwrap();
    let boundary = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/yichen-maintenance")
        .canonicalize().unwrap();
    assert_eq!(root.parent(), Some(boundary.as_path()));
    assert!(root.file_name().unwrap().to_str().unwrap().starts_with(".program-activation-"));
    let phase = std::env::var("YICHEN_TEST_KNOWLEDGE_PHASE").unwrap();
    let data = root.join(match phase.as_str() {
        "seed-v6" | "upgrade-v8" | "reopen-v8" => "program/data",
        "read-witness-v6" => "witness/data",
        _ => panic!("unexpected owner phase"),
    });
    assert_eq!(data.canonicalize().unwrap(), data);
    let cluster = data.join("postgres/cluster");
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").unwrap());
    let mut secret = String::new();
    std::io::stdin().take(65).read_to_string(&mut secret).unwrap();
    assert_eq!(secret.len(), 64);
    let credential = BootstrapCredential::from_secret(secret).unwrap();
    if phase == "seed-v6" {
        fs::create_dir(data.join("postgres")).unwrap();
        PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    }
    assert_eq!(cluster.canonicalize().unwrap(), cluster);
    assert_eq!(fs::read_to_string(cluster.join("PG_VERSION")).unwrap().trim(), "17");
    assert!(!cluster.join("postmaster.pid").exists());
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(sha256_bytes(WORKSPACE.as_bytes())[..32].to_owned()).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let current = crate::xingshi_formal_migration_set().unwrap();
        let prefix = |len: usize| MigrationSet::new(current.module().clone(),
            current.migrations()[..len].to_vec()).unwrap();
        let (v6, v8) = (prefix(6), prefix(8));
        if phase == "seed-v6" {
            catalog.ensure_workspace_database(&key).unwrap();
            catalog.apply_migrations(&target, &yichen_jobs::job_migration_set().unwrap()).unwrap();
            catalog.apply_migrations(&target, &v6).unwrap();
            catalog.apply_migrations(&target, &crate::beichen_governance_migration_set().unwrap()).unwrap();
            catalog.connect(&target).unwrap().execute(
                "INSERT INTO yichen_xingshi.temporary_knowledge_records
                (workspace_id,knowledge_id,content,tags_json,source_refs_json,recorded_at_unix_ms,
                 write_lease_id,revision,created_at_unix_ms,updated_at_unix_ms)
                VALUES ($1,'legacy',$2,'[\"legacy-tag\"]','[]',1,'lease',1,1,1)", &[&WORKSPACE, &OLD]).unwrap();
        }
        if phase != "reopen-v8" {
            assert_eq!(catalog.migration_status(&target, &v6).unwrap().current_version, 6);
            assert_eq!(catalog.migration_status(&target, &v8).unwrap().pending_versions, vec![7, 8]);
            let row = catalog.connect(&target).unwrap().query_one(
                "SELECT content, revision::bigint, tags_json->>0 FROM yichen_xingshi.temporary_knowledge_records
                 WHERE workspace_id=$1 AND knowledge_id='legacy'", &[&WORKSPACE]).unwrap();
            assert_eq!((row.get::<_, &str>(0), row.get::<_, i64>(1)), (OLD, 1));
            assert_eq!(row.get::<_, &str>(2), "legacy-tag");
        }
        if phase == "upgrade-v8" {
            assert_eq!(catalog.apply_migrations(&target, &v8).unwrap().applied_versions, vec![7, 8]);
        }
        if matches!(phase.as_str(), "upgrade-v8" | "reopen-v8") {
            assert_eq!(catalog.migration_status(&target, &v8).unwrap().current_version, 8);
            assert_eq!(catalog.migration_status(&target, &v6).unwrap_err().kind(),
                PostgresRuntimeErrorKind::MigrationDatabaseAhead);
            let store = crate::PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
            let query = serde_json::from_value(json!({"scope":"temporary", "id":"legacy"})).unwrap();
            let read = || store.read_knowledge(WORKSPACE, &query).unwrap().record;
            if phase == "upgrade-v8" {
                assert_eq!(read().content.as_deref(), Some(OLD));
                let request = serde_json::from_value(json!({"scope":"temporary",
                    "target":{"id":"legacy","revision":1},"title":"Edited after the backup","content":NEW})).unwrap();
                store.write_knowledge(WORKSPACE, "after-cold-snapshot", 2, request).unwrap();
            }
            let updated = read();
            assert_eq!(updated.content.as_deref(), Some(NEW));
            assert_eq!(updated.revision, 2);
        }
    }
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).unwrap();
    assert!(!cluster.join("postmaster.pid").exists());
}

struct PayloadFixtureDirectory {
    root: PathBuf,
    base: PathBuf,
}

impl PayloadFixtureDirectory {
    fn new() -> Self {
        let base = std::env::var_os("YICHEN_ARTIFACT_OUTPUT").map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp"));
        fs::create_dir_all(&base).expect("test directory base");
        let base = base.canonicalize().expect("canonical test base");
        let root = base.join(format!("memory-payload-{}", unique_test_id()));
        fs::create_dir(&root).expect("unique synthetic fixture directory");
        Self { root, base }
    }
}

impl Drop for PayloadFixtureDirectory {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let checked = self.root.canonicalize().expect("fixture cleanup path");
            assert!(checked.starts_with(&self.base) && checked != self.base);
            fs::remove_dir_all(checked).expect("remove only synthetic fixture");
        }
    }
}

fn metadata_for_memory_row(row: &Value) -> RestoreTableMetadata {
    let mut columns = row.as_object().expect("row").keys().cloned().collect::<Vec<_>>();
    columns.extend(["payload_storage".to_owned(), "payload_manifest_json".to_owned(),
        "payload_write_fields".to_owned()]);
    RestoreTableMetadata {
        primary_key_columns: vec!["workspace_id".to_owned()],
        mutable_columns: columns.iter().filter(|column| *column != "workspace_id").cloned().collect(),
        columns,
    }
}

#[test]
fn legacy_inline_memory_restore_cannot_normalize_a_segment_placeholder() {
    let inline = json!({
        "workspace_id": "synthetic", "content": "full text",
        "final_standard_information_json": {"information_id": "synthetic-source"},
        "body_parts_json": [{"kind": "text", "text": "full text"}],
    });
    let metadata = metadata_for_memory_row(&inline);
    let normalized = normalize_inline_memory_restore_row("formal_memory_records", &metadata, &inline)
        .expect("exact legacy inline upgrade");
    assert_eq!(normalized["content"], "full text");
    assert_eq!(normalized["payload_storage"], "inline");
    assert!(normalized["payload_manifest_json"].is_null());
    assert_eq!(normalized["payload_write_fields"], json!([]));
    validate_current_restore_row_shape(&metadata, normalized.as_ref()).expect("current shape");

    let mut incomplete = inline.clone();
    incomplete["final_standard_information_json"] = json!({});
    assert!(normalize_inline_memory_restore_row("formal_memory_records", &metadata, &incomplete).is_err());
    incomplete = normalized.into_owned();
    incomplete["payload_storage"] = json!("segmented");
    incomplete["payload_manifest_json"] = json!({"sha256": "not-a-proof"});
    assert!(normalize_inline_memory_restore_row("formal_memory_records", &metadata, &incomplete).is_err());
}

#[test]
fn backup_memory_compatibility_preserves_the_historical_inventories() {
    let old = backup_table_spec_fingerprint_for_memory_version_sha256(4).expect("v4 fingerprint");
    let v5 = backup_table_spec_fingerprint_for_memory_version_sha256(5).expect("v5 fingerprint");
    let v6 = backup_table_spec_fingerprint_for_memory_version_sha256(6).expect("v6 fingerprint");
    let v7 = backup_table_spec_fingerprint_for_memory_version_sha256(7).expect("v7 fingerprint");
    let current = current_backup_table_spec_fingerprint_sha256().expect("v8 fingerprint");
    assert_ne!(old, v6);
    assert_eq!(v5, v6);
    assert_ne!(v6, v7);
    assert_eq!(v7, current, "v8 adds fields, not backup table queries");
    assert!(backup_table_spec_fingerprint_for_memory_version_sha256(3).is_err());
    assert!(backup_table_spec_fingerprint_for_memory_version_sha256(9).is_err());
    for table in ["formal_memory_records", "formal_memory_organizer_inputs"] {
        let spec = BACKUP_SPECS.iter().find(|spec| spec.table_name == table).expect("backup spec");
        assert!(spec.query.contains("_logical"));
        assert!(spec.query.contains("'payload_storage', 'inline'"));
    }
}

#[test]
fn calibration_fingerprint_projects_only_exact_version_bound_source_checks() {
    for &(relation, constraint) in CALIBRATION_SOURCE_REFERENCE_CONSTRAINTS {
        for memory_version in [4, 5] {
            for schema_version in [4, 5, 6] {
                let definition = if schema_version == 6 {
                    CALIBRATION_SOURCE_REFS_CHECK
                } else {
                    PRECALIBRATION_SOURCE_REFS_CHECK
                };
                assert_eq!(backup_source_reference_constraint_definition(
                    memory_version, schema_version, relation, constraint, "c", definition,
                ).expect("exact historical projection"), PRECALIBRATION_SOURCE_REFS_CHECK);
            }
        }
        assert_eq!(backup_source_reference_constraint_definition(
            6, 6, relation, constraint, "c", CALIBRATION_SOURCE_REFS_CHECK,
        ).expect("current definition"), CALIBRATION_SOURCE_REFS_CHECK);
        assert!(backup_source_reference_constraint_definition(
            5, 6, relation, constraint, "c", PRECALIBRATION_SOURCE_REFS_CHECK,
        ).is_err(), "v6 ledger must not disguise an unrelaxed constraint");
        assert!(backup_source_reference_constraint_definition(
            5, 5, relation, constraint, "c", CALIBRATION_SOURCE_REFS_CHECK,
        ).is_err(), "pre-v6 ledger must not disguise an early relaxation");
        for definition in ["CHECK (true)", "CHECK (jsonb_typeof(source_refs_json) = 'object'::text)"] {
            assert!(backup_source_reference_constraint_definition(
                5, 6, relation, constraint, "c", definition,
            ).is_err());
        }
        assert_eq!(backup_source_reference_constraint_definition(
            5, 6, "unrelated.table", constraint, "c", "CHECK (false)",
        ).expect("unrelated relation remains fingerprinted"), "CHECK (false)");
        assert_eq!(backup_source_reference_constraint_definition(
            5, 6, relation, "unrelated_check", "c", "CHECK (false)",
        ).expect("unrelated constraint remains fingerprinted"), "CHECK (false)");
    }
}

fn calibration_historical_backup_fixture(
    client: &mut Client,
    backup_root: &Path,
    workspace: &str,
    version: u32,
) -> (BackupRequest, String, XingshiBackupManifest) {
    assert!(supported_backup_schema(version));
    let request = BackupRequest {
        backup_id: format!("xbackup_calibration_v{version}"),
        run_id: format!("calibration-export-v{version}"),
        workspace_id: workspace.to_owned(),
        period_key: "2026-10".to_owned(),
        created_at_unix_ms: 1,
    };
    let directory = backup_root.join(&request.backup_id);
    fs::create_dir_all(&directory).expect("historical snapshot directory");
    let high_watermark = capture_backup_change_ledger_high_watermark(client, workspace)
        .expect("actual historical snapshot watermark");
    let mut transaction = client.build_transaction().isolation_level(IsolationLevel::Serializable)
        .read_only(true).start().expect("historical database snapshot");
    let schema_fingerprint = postgres_schema_fingerprint_for_memory_version_sha256(&mut transaction, version)
        .expect("actual pre-v6 schema fingerprint, never a fabricated hash");
    let mut tables = Vec::new();
    for spec in backup_specs_for_version(version).expect("historical logical inventory") {
        let query = match (version, spec.table_name) {
            (4, "formal_memory_records") => V4_INLINE_MEMORY_RECORD_BACKUP_QUERY,
            (4, "formal_memory_organizer_inputs") => V4_INLINE_MEMORY_INPUT_BACKUP_QUERY,
            _ => spec.query,
        };
        let rows = transaction.query(query, &[&workspace]).expect("actual historical rows");
        let mut file = File::create(directory.join(spec.file_name)).expect("historical table file");
        let mut digest = Sha256::new();
        let mut byte_count = 0;
        let mut physical_entry_count = 0;
        let mut first_key = None;
        let mut last_key = None;
        for row in &rows {
            let key = row.get::<_, String>("backup_key");
            let value: Value = serde_json::from_str(&row.get::<_, String>("payload"))
                .expect("historical logical row JSON");
            physical_entry_count += write_chunked_backup_value(
                &mut file, &mut digest, &mut byte_count, &key, &value,
            ).expect("standard RecoverySnapshot row encoding");
            first_key.get_or_insert_with(|| key.clone());
            last_key = Some(key);
        }
        finish_staged_backup_file(file).expect("closed historical table file");
        tables.push(XingshiBackupTableManifest {
            table_name: spec.table_name.to_owned(), file_name: spec.file_name.to_owned(),
            logical_row_count: rows.len() as u64, physical_entry_count, byte_count,
            sha256: format!("{:x}", digest.finalize()), first_key, last_key,
        });
    }
    transaction.commit().expect("read-only historical snapshot committed");
    let (incremental_anchor_tail_sha256, _) = incremental_anchor_tail_sha256(&directory, &tables)
        .expect("real historical snapshot anchor");
    let manifest = XingshiBackupManifest {
        schema_version: XINGSHI_JSONL_BACKUP_SCHEMA_VERSION,
        postgres_migration_version: version,
        postgres_schema_fingerprint_sha256: schema_fingerprint,
        table_spec_fingerprint_sha256: backup_table_spec_fingerprint_for_memory_version_sha256(version)
            .expect("historical table specification"),
        backup_id: request.backup_id.clone(), source_run_id: request.run_id.clone(),
        workspace_id: request.workspace_id.clone(), period_key: request.period_key.clone(),
        period_key_semantics: XingshiBackupPeriodKeySemantics::ScheduleLabel,
        application_version: "calibration-v6-test".to_owned(), created_at_unix_ms: request.created_at_unix_ms,
        export_purpose: XingshiBackupExportPurpose::RecoverySnapshot,
        recovery_capability: XingshiBackupRecoveryCapability::EmptyOrReplaceWorkspace,
        nonterminal_policy: XingshiBackupNonterminalPolicy::ExcludeExporterRequireOthersTerminal,
        restore_requires_offline_worker_fence: true,
        restore_receipt_policy: XingshiRestoreReceiptPolicy::TargetLocalAppendOnlyExcluded,
        backup_receipt_path_semantics: XingshiBackupReceiptPathSemantics::ImportedPathsAuditOnlyUnavailable,
        includes_job_queue: false, includes_host_artifacts: false, includes_restore_receipts: false,
        change_ledger_high_watermark: high_watermark, incremental_anchor_tail_sha256, tables,
    };
    let mut manifest_bytes = canonical_json_bytes(&manifest).expect("historical manifest bytes");
    manifest_bytes.push(b'\n');
    let manifest_sha256 = sha256_bytes(&manifest_bytes);
    fs::write(directory.join("manifest.json"), manifest_bytes).expect("historical manifest file");
    load_and_verify_backup(&directory, &request, "calibration-v6-test")
        .expect("historical artifact verifies before any v6 migration");
    (request, manifest_sha256, manifest)
}

#[test]
#[ignore = "requires prepared PostgreSQL runtime; operates only on a synthetic cluster"]
fn knowledge_extensions_v8_upgrade_query_internalize_and_restore() {
    use crate::{KnowledgeInternalizeRequest, KnowledgeListRequest, KnowledgeReadRequest,
        KnowledgeWriteRequest, PostgresXingshiFormalStore};
    use yichen_postgres_runtime::{BackupKind, BootstrapCredential, DatabaseTarget,
        MigrationApplyHook, MigrationSet, PostgresBackupService, PostgresClusterInitializer,
        PostgresProcessManager, PostgresRuntimeErrorKind, WorkspaceDatabaseKey};

    let directory = PayloadFixtureDirectory::new();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = directory.root.join("cluster");
    let secret = unique_test_id();
    let credential = BootstrapCredential::from_secret(secret.clone()).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().expect("start the synthetic cluster");
    let catalog = manager.database_catalog().unwrap();
    let workspace = "knowledge-v8-fixture";
    let migrations = crate::xingshi_formal_migration_set().unwrap();
    let historical = |version| MigrationSet::new(migrations.module().clone(),
        migrations.migrations()[..version].to_vec()).unwrap();
    let v6 = historical(6);
    let v7 = historical(7);
    let targets = ["source", "v6-restore", "v7-restore", "v8-restore"].map(|name| {
        let key = WorkspaceDatabaseKey::new(sha256_bytes(name.as_bytes())[..32].to_owned()).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&target, &yichen_jobs::job_migration_set().unwrap()).unwrap();
        target
    });
    catalog.apply_migrations(&targets[0], &v6).expect("immutable v1-v6 prefix");
    let governance = crate::beichen_governance_migration_set().unwrap();
    catalog.apply_migrations(&targets[0], &governance).expect("historical owner dependencies");
    let mut source = catalog.connect(&targets[0]).unwrap();
    source.execute("INSERT INTO yichen_xingshi.temporary_knowledge_records
        (workspace_id,knowledge_id,content,tags_json,source_refs_json,recorded_at_unix_ms,
         write_lease_id,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,'source-v7','The only historical body marker','[\"old-tag\"]','[]',1,'lease',1,1,1)",
        &[&workspace]).unwrap();
    source.execute("INSERT INTO yichen_xingshi.formal_settings
        (workspace_id,enabled,timezone_name,binding_profile_id,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,TRUE,'UTC',$2,1,1,1)", &[&workspace, &crate::XINGSHI_FORMAL_BINDING_PROFILE_ID]).unwrap();
    let backups = directory.root.join("snapshots");
    let historic_v6 = calibration_historical_backup_fixture(&mut source, &backups, workspace, 6);
    drop(source);
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).expect("cleanly stop the v6 owner");
    assert!(!cluster.join("postmaster.pid").exists(), "do not copy a running cluster");
    let cold = directory.root.join("v6-cold-snapshot");
    copy_stopped_knowledge_fixture(&cluster, &cold);

    manager.start().expect("cold reopen of the v6 source owner");
    let catalog = manager.database_catalog().unwrap();
    let mut source = catalog.connect(&targets[0]).unwrap();
    let preflight = || {
        let service = PostgresBackupService::new(&catalog, &directory.root.join("migration-preflight"),
            "0.2.3").expect("standard workspace PG preflight");
        let dump = service.create_backup(&targets[0], BackupKind::MigrationPreflight).unwrap();
        let check = service.validate_restore(&dump).expect("preflight pg_restore and ledger verification");
        assert_eq!(check.backup_id, dump.manifest().backup_id);
        assert!(check.temporary_database_removed && dump.manifest().dump_size_bytes > 0);
        dump.manifest().backup_id.clone()
    };
    let before_v7 = preflight();
    let fault = v7.clone().with_apply_hooks(vec![MigrationApplyHook::new(7, "SELECT 1;").unwrap()
        .with_completion_sql("SELECT 1 / 0;").unwrap()]).unwrap();
    assert_eq!(catalog.apply_migrations(&targets[0], &fault).unwrap_err().kind(),
        PostgresRuntimeErrorKind::MigrationApplyFailed);
    assert_eq!(catalog.migration_status(&targets[0], &migrations).unwrap().pending_versions, vec![7, 8]);
    assert_eq!(historic_v6.2.postgres_schema_fingerprint_sha256,
        postgres_schema_fingerprint_for_memory_version_sha256(&mut source, 6).unwrap());
    let upgraded = catalog.apply_migrations(&targets[0], &v7).expect("nonempty v6 to v7");
    assert_eq!((upgraded.previous_version, upgraded.current_version, upgraded.applied_versions), (6, 7, vec![7]));
    let title = source.query_one("SELECT title FROM yichen_xingshi.temporary_knowledge_records
        WHERE workspace_id=$1 AND knowledge_id='source-v7'", &[&workspace]).unwrap();
    assert!(title.get::<_, Option<String>>(0).is_none(), "v7 does not invent a title for v6");
    source.execute("UPDATE yichen_xingshi.temporary_knowledge_records SET title='Old temporary'
        WHERE workspace_id=$1 AND knowledge_id='source-v7'", &[&workspace]).unwrap();
    source.execute("INSERT INTO yichen_xingshi.formal_knowledge_records
        (workspace_id,knowledge_id,title,content,tags_json,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,'target-v7','Old formal','Original formal body','[]',1,1,1)", &[&workspace]).unwrap();
    let historic = calibration_historical_backup_fixture(&mut source, &backups, workspace, 7);
    let before_v8 = preflight();
    let upgraded = catalog.apply_migrations(&targets[0], &migrations).expect("upgrade the real v7 catalog");
    assert_eq!((upgraded.previous_version, upgraded.current_version, upgraded.applied_versions), (7, 8, vec![8]));
    assert_eq!(catalog.migration_status(&targets[0], &v6).unwrap_err().kind(),
        PostgresRuntimeErrorKind::MigrationDatabaseAhead, "the v6 owner cannot adopt v8 data");
    assert_eq!(catalog.migration_status(&targets[0], &v7).unwrap_err().kind(),
        PostgresRuntimeErrorKind::MigrationDatabaseAhead, "the v7 owner cannot adopt v8 data");
    assert_eq!(historic.2.postgres_schema_fingerprint_sha256,
        postgres_schema_fingerprint_for_memory_version_sha256(&mut source, 7).unwrap());
    let store = PostgresXingshiFormalStore::new(catalog.connect(&targets[0]).unwrap());
    let list = |scope, query: Option<&str>, limit, offset, full| {
        let request: KnowledgeListRequest = serde_json::from_value(json!({"scope":scope,"query":query,
            "limit":limit,"offset":offset})).unwrap();
        serde_json::to_value(store.list_knowledge(workspace, &request, full).unwrap()).unwrap()
    };
    let read = |scope, id: &str| {
        let request: KnowledgeReadRequest = serde_json::from_value(json!({"scope":scope,"id":id})).unwrap();
        serde_json::to_value(store.read_knowledge(workspace, &request).unwrap()).unwrap()
    };
    let write = |key, now, payload| {
        let request: KnowledgeWriteRequest = serde_json::from_value(payload).unwrap();
        serde_json::to_value(store.write_knowledge(workspace, key, now, request).unwrap()).unwrap()
    };
    assert_eq!(read("temporary", "source-v7")["custom_fields"], json!({}));
    assert_eq!(read("formal", "target-v7")["field_schema_snapshot"], json!([]));
    let change_log = json!({"key":"change_log","label":"Change log","description":"", "kind":"text","count":null});
    let legacy_log = json!({"key":"change_log","label":"An existing custom field","description":"", "kind":"tags","count":null});
    let old_source = write("source-extension", 2, json!({"scope":"temporary", "target":{"id":"source-v7","revision":1},
        "title":"Old temporary", "content":"The only historical body marker",
        "custom_fields":{"keywords":["shared", "historic"], "retired_note":["first persistent note", "first persistent note"],
            "change_log":[" Supplement archived details "]},
        "field_schema_snapshot":[{"key":"keywords","label":"Historic keywords","description":"", "kind":"tags","count":25},
            {"key":"retired_note","label":"Old note","description":"", "kind":"text","count":null}, change_log]}));
    let old_source_ref = json!({"id":"source-v7","revision":old_source["record"]["revision"]});
    assert_eq!(old_source["record"]["tags"], json!(["old-tag"]));
    assert!(old_source["record"].get("custom_fields").is_none());
    let source_history = "1970-01-01T00:00:00.002Z | Supplement archived details";
    assert_eq!(read("temporary", "source-v7")["custom_fields"]["change_log"], json!([source_history]));
    let noop = write("reason-only", 3, json!({"scope":"temporary", "target":old_source_ref,
        "title":"Old temporary", "content":"The only historical body marker",
        "custom_fields":{"change_log":["Not a real edit"]}, "field_schema_snapshot":[change_log]}));
    assert_eq!(noop["disposition"], "unchanged");
    assert_eq!(noop["record"]["revision"], old_source_ref["revision"]);
    assert_eq!(read("temporary", "source-v7")["custom_fields"]["change_log"], json!([source_history]));
    let second = write("second-source", 3, json!({"scope":"temporary", "title":"Different title",
        "content":"A second body", "related_limit":1,
        "custom_fields":{"keywords":["shared", "next"], "unknown_value":["Unique_Unknown_Value"],
            "change_log":["First reason", "Second reason"]},
        "field_schema_snapshot":[{"key":"keywords","label":"New keywords","description":"", "kind":"tags","count":null}, change_log]}));
    assert_eq!(second["related"][0]["id"], "source-v7");
    assert_eq!(second["related"][0]["shared_tags"], json!(["shared"]));
    assert!(second["related"][0].get("custom_fields").is_none());
    let second_ref = json!({"id":second["record"]["id"],"revision":second["record"]["revision"]});
    let first_reason = "1970-01-01T00:00:00.003Z | First reason";
    let second_reason = "1970-01-01T00:00:00.003Z | Second reason";
    assert_eq!(read("temporary", second_ref["id"].as_str().unwrap())["custom_fields"]["change_log"],
        json!([first_reason, second_reason]));
    assert_eq!(list("temporary", Some("HISTORICAL BODY"), 10, 0, false)["total"], 1);
    assert_eq!(list("temporary", Some("old-tag"), 10, 0, false)["total"], 1);
    assert_eq!(list("temporary", Some("historic"), 1, 9, false)["total"], 1);
    assert_eq!(list("temporary", Some("historic"), 1, 9, false)["records"], json!([]));
    assert_eq!(list("temporary", Some("unique_unknown_value"), 10, 0, false)["total"], 1);
    assert_eq!(list("temporary", Some("unique unknown value"), 10, 0, false)["total"], 0);
    assert_eq!(list("temporary", Some("retired_note"), 10, 0, false)["total"], 0);
    assert_eq!(list("temporary", None, 1, 0, true)["next_offset"], 1);
    assert_eq!(list("temporary", None, 1, 1, true)["records"][0]["custom_fields"]["retired_note"],
        json!(["first persistent note", "first persistent note"]));
    let query: KnowledgeListRequest = serde_json::from_value(json!({"scope":"temporary"})).unwrap();
    assert_eq!(store.list_knowledge("different-workspace", &query, true).unwrap().total, 0);

    let internalize = |rev| {
        let request: KnowledgeInternalizeRequest = serde_json::from_value(json!({
            "sources":[old_source_ref, second_ref], "target":{"id":"target-v7","revision":rev},
            "entry":{"title":"Combined formal", "content":"Combined body",
                "custom_fields":{"formal_note":["explicit formal value"], "change_log":["Merge matched findings"]},
                "field_schema_snapshot":[change_log]}, "related_limit":0
        })).unwrap();
        store.internalize_knowledge(workspace, "merge", 4, request)
    };
    assert_eq!(internalize(99).unwrap_err().kind(), XingshiFormalErrorKind::Conflict);
    assert_eq!(list("pending", None, 10, 0, false)["total"], 2);
    assert_eq!(read("formal", "target-v7")["content"], "Original formal body");
    let result = internalize(1).expect("atomic formal update and both source marks");
    assert_eq!(result.internalized.len(), 2);
    assert_eq!(list("pending", None, 10, 0, false)["total"], 0);
    let formal = read("formal", "target-v7");
    let keywords = formal["custom_fields"]["keywords"].as_array().unwrap();
    assert_eq!(keywords.len(), 3);
    for expected in ["shared", "historic", "next"] {
        assert!(keywords.contains(&json!(expected)));
    }
    let unknown = json!(["Unique_Unknown_Value"]);
    assert_eq!(formal["custom_fields"]["unknown_value"], unknown);
    assert_eq!(formal["custom_fields"]["retired_note"], json!(["first persistent note", "first persistent note"]));
    assert_eq!(formal["custom_fields"]["formal_note"], json!(["explicit formal value"]));
    let history = formal["custom_fields"]["change_log"].as_array().unwrap();
    assert_eq!(history.len(), 4);
    for entry in [source_history, first_reason, second_reason] {
        assert!(history.contains(&json!(entry)), "source history keeps its original timestamp");
    }
    assert_eq!(history.last(), Some(&json!("1970-01-01T00:00:00.004Z | Merge matched findings")));
    let expected_snapshot = formal["field_schema_snapshot"].clone();
    write("old-client-edit", 5, json!({"scope":"formal", "target":{"id":"target-v7","revision":formal["revision"]},
        "title":"Edited without extensions", "content":"Revised body"}));
    let updated = read("formal", "target-v7");
    assert_eq!(updated["custom_fields"], formal["custom_fields"], "omitting a retired field does not fabricate a reason");
    assert_eq!(updated["field_schema_snapshot"], expected_snapshot);
    assert_eq!(list("formal", Some("Unique_Unknown_Value"), 10, 0, false)["total"], 1);

    let link_source = write("ordinary-log", 6, json!({"scope":"temporary", "title":"Another record",
        "content":"Another source body", "custom_fields":{"change_log":["Ordinary value"]},
        "field_schema_snapshot":[legacy_log], "related_limit":0}));
    let link_id = link_source["record"]["id"].as_str().unwrap();
    assert_eq!(read("temporary", link_id)["custom_fields"]["change_log"], json!(["Ordinary value"]));
    let patched_link = write("replace-ordinary-log", 7, json!({"scope":"temporary", "title":"Another record",
        "content":"Another source body", "custom_fields":{"change_log":["Raw ordinary replacement"]},
        "field_schema_snapshot":[legacy_log], "related_limit":0,
        "target":{"id":link_id,"revision":link_source["record"]["revision"]}}));
    assert_eq!(read("temporary", link_id)["custom_fields"]["change_log"], json!(["Raw ordinary replacement"]));
    let link: KnowledgeInternalizeRequest = serde_json::from_value(json!({
        "sources":[{"id":link_id,"revision":patched_link["record"]["revision"]}],
        "target":{"id":"target-v7","revision":updated["revision"]}, "related_limit":0,
    })).unwrap();
    store.internalize_knowledge(workspace, "associate", 8, link).expect("associate without fabricating an edit");
    let associated = read("formal", "target-v7");
    assert_eq!(associated["content"], updated["content"]);
    let mut expected_history = history.clone();
    expected_history.push(json!("Raw ordinary replacement"));
    assert_eq!(associated["custom_fields"]["change_log"], json!(expected_history));
    let changed_shape = write("shape-changed", 9, json!({"scope":"formal", "title":"Edited without extensions",
        "content":"Revised body", "custom_fields":{"change_log":["Raw compatible archive value"]},
        "field_schema_snapshot":[legacy_log], "related_limit":0,
        "target":{"id":"target-v7","revision":associated["revision"]}}));
    expected_history.push(json!("Raw compatible archive value"));
    write("empty-history-patch", 10, json!({"scope":"formal", "title":"Edited without extensions",
        "content":"Revised body", "custom_fields":{"change_log":[]}, "field_schema_snapshot":[change_log],
        "target":{"id":"target-v7","revision":changed_shape["record"]["revision"]}}));
    let updated = read("formal", "target-v7");
    assert_eq!(updated["custom_fields"]["change_log"], json!(expected_history));
    assert_eq!(updated["field_schema_snapshot"], expected_snapshot);

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
    let claim_backup = |suffix, period: &str, now| store.claim_period(crate::ClaimPeriodRequest {
        run_id: format!("knowledge-v8-backup-run-{suffix}"), job_id: format!("knowledge-v8-backup-job-{suffix}"),
        workspace_id: workspace.to_owned(), task_kind: crate::FormalTaskKind::MonthlyBackup,
        period_key: period.to_owned(), trigger_kind: "manual".to_owned(), timezone_name: "UTC".to_owned(),
        window_start_unix_ms: now, window_end_exclusive_unix_ms: now + 1,
        graph_id: "knowledge-fixture-backup".to_owned(), graph_hash: "1".repeat(64), binding_version: 1,
        prompt_bundle_hash: "2".repeat(64), output_contract_version: 1, route: json!({}),
        source_selection: None, supersession_kind: None, supersedes_run_id: None,
        source_fingerprint_sha256: None, now_unix_ms: now,
    }).expect("claim the owner backup without a provider").run;
    let run = claim_backup("genesis", "2026-10", now);
    let backup = BackupRequest { backup_id: "xbackup_knowledge_v8".to_owned(),
        run_id: run.run_id.clone(), workspace_id: workspace.to_owned(), period_key: run.period_key.clone(),
        created_at_unix_ms: run.created_at_unix_ms };
    let service = XingshiJsonlBackupService::new(catalog.connect(&targets[0]).unwrap(),
        &backups, "calibration-v6-test").unwrap();
    let queue = yichen_jobs::PostgresJobQueue::new(catalog.connect(&targets[0]).unwrap());
    let fence = super::backup_audit_tests::claim_incremental_backup_step(
        &store, &queue, &run, "knowledge-v8-backup-worker", now, 808,
    );
    let initial = service.create_incremental_backup_fenced(backup.clone(), &fence, now + 4)
        .expect("production v8 first monthly backup");
    assert_eq!(initial.disposition, IncrementalBackupCreateDisposition::BaselineAndAppended);
    assert_eq!(initial.manifest.previous_segment_id, None);
    assert_eq!(initial.manifest.change_count, 0);
    let exported = initial.baseline_backup.expect("full recovery anchor");
    assert_eq!(exported.manifest.postgres_migration_version, 8);
    assert_eq!(exported.manifest.tables.iter().find(|t| t.table_name == FORMAL_KNOWLEDGE_TABLE)
        .unwrap().logical_row_count, 1);
    super::backup_audit_tests::finalize_incremental_backup_run(&store, &queue, &run, &fence, now + 6);
    let current = (backup.clone(), exported.manifest_sha256.clone(), exported.manifest);
    for (target, (backup, expected_manifest_sha256, manifest)) in targets[1..].iter().zip([historic_v6, historic, current]) {
        catalog.apply_migrations(target, &migrations).expect("isolated current restore owner");
        catalog.apply_migrations(target, &governance).expect("restore owner dependencies");
        let service = XingshiJsonlBackupService::new(catalog.connect(target).unwrap(),
            &backups, "calibration-v6-test").unwrap();
        let receipt = service.restore_backup_offline(XingshiOfflineRestoreRequest {
            restore_id: format!("restore-knowledge-v{}", manifest.postgres_migration_version), backup,
            expected_manifest_sha256, offline_fence_id:"synthetic-offline".to_owned(),
            mode:XingshiRestoreMode::RequireEmpty, restored_at_unix_ms:now + 1_000,
        }).expect("real restore using historical and current catalogs");
        assert_eq!(receipt.restored_row_counts["temporary_knowledge_records"],
            if manifest.postgres_migration_version == 8 { 3 } else { 1 });
        assert!(receipt.restored_row_error_counts.values().all(|count| *count == 0));
        let mut inspect = catalog.connect(target).unwrap();
        let old = inspect.query_one("SELECT title,content,tags_json FROM yichen_xingshi.temporary_knowledge_records
            WHERE workspace_id=$1 AND knowledge_id='source-v7'", &[&workspace]).unwrap();
        assert_eq!(old.get::<_, String>(1), "The only historical body marker");
        assert_eq!(old.get::<_, Value>(2), json!(["old-tag"]));
        if manifest.postgres_migration_version == 6 {
            assert!(old.get::<_, Option<String>>(0).is_none());
            assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_knowledge_records
                WHERE workspace_id=$1", &[&workspace]).unwrap().get::<_, i64>(0), 0);
            continue;
        }
        assert_eq!(receipt.restored_row_counts[FORMAL_KNOWLEDGE_TABLE], 1);
        let row = inspect.query_one("SELECT title,custom_fields_json,field_schema_snapshot_json
            FROM yichen_xingshi.formal_knowledge_records WHERE workspace_id=$1 AND knowledge_id='target-v7'",
            &[&workspace]).unwrap();
        if manifest.postgres_migration_version == 7 {
            assert_eq!(row.get::<_, &str>(0), "Old formal");
            assert_eq!(row.get::<_, Value>(1), json!({}));
            assert_eq!(row.get::<_, Value>(2), json!([]));
        } else {
            assert_eq!(row.get::<_, &str>(0), "Edited without extensions");
            assert_eq!(row.get::<_, Value>(1), updated["custom_fields"]);
            assert_eq!(row.get::<_, Value>(2), expected_snapshot);
        }
    }

    write("next-month-edit", now + 20, json!({
        "scope":"formal", "target":{"id":"target-v7","revision":updated["revision"]},
        "title":"Title after clean anchor", "content":"Formal entry body after the first delta"
    }));
    let later = read("formal", "target-v7");
    assert_eq!(later["custom_fields"], updated["custom_fields"]);
    assert_eq!(later["field_schema_snapshot"], expected_snapshot);
    let run = claim_backup("delta", "2026-11", now + 22);
    let fence = super::backup_audit_tests::claim_incremental_backup_step(
        &store, &queue, &run, "knowledge-v8-delta-worker", now + 22, 809,
    );
    let delta_request = BackupRequest {
        backup_id: "xbackup_knowledge_v8_delta".to_owned(),
        run_id: run.run_id.clone(), workspace_id: workspace.to_owned(),
        period_key: run.period_key.clone(), created_at_unix_ms: run.created_at_unix_ms,
    };
    let delta = service.create_incremental_backup_fenced(delta_request.clone(), &fence, now + 26)
        .expect("append one nonempty change segment to the matching anchor");
    assert_eq!(delta.disposition, IncrementalBackupCreateDisposition::Appended);
    assert_eq!(delta.manifest.previous_segment_id.as_deref(), Some(initial.segment_id.as_str()));
    assert_eq!(delta.manifest.baseline_manifest_sha256, exported.manifest_sha256);
    assert!(delta.manifest.change_count > 0 && delta.baseline_backup.is_none());
    let retry = service.create_incremental_backup_fenced(delta_request, &fence, now + 27)
        .expect("lost segment receipt recovered without moving the cursor again");
    assert_eq!(retry.disposition, IncrementalBackupCreateDisposition::Existing);
    assert_eq!(retry.manifest_sha256, delta.manifest_sha256);
    assert_eq!(retry.segment_id, delta.segment_id);
    super::backup_audit_tests::finalize_incremental_backup_run(&store, &queue, &run, &fence, now + 30);
    drop(queue);
    drop(service);
    drop(store);
    drop(source);
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).expect("close all committed v8 data");
    manager.start().expect("cold reopen of the upgraded owner");
    let catalog = manager.database_catalog().unwrap();
    let store = PostgresXingshiFormalStore::new(catalog.connect(&targets[0]).unwrap());
    let request: KnowledgeReadRequest = serde_json::from_value(json!({"scope":"formal","id":"target-v7"})).unwrap();
    assert_eq!(serde_json::to_value(store.read_knowledge(workspace, &request).unwrap()).unwrap(), later);
    let restore = XingshiJsonlBackupService::new(catalog.connect(&targets[3]).unwrap(),
        &backups, "calibration-v6-test").unwrap();
    let restored = restore.restore_backup_offline(XingshiOfflineRestoreRequest {
        restore_id: "restore-knowledge-v8-with-delta".to_owned(),
        backup, expected_manifest_sha256: exported.manifest_sha256,
        offline_fence_id: "synthetic-offline".to_owned(), mode: XingshiRestoreMode::ReplaceWorkspace,
        restored_at_unix_ms: now + 2_000,
    }).expect("restore the verified v8 baseline plus its actual new delta");
    assert!(restored.restored_row_error_counts.values().all(|count| *count == 0));
    let target_store = PostgresXingshiFormalStore::new(catalog.connect(&targets[3]).unwrap());
    assert_eq!(serde_json::to_value(target_store.read_knowledge(workspace, &request).unwrap()).unwrap(), later);
    drop(target_store);
    drop(restore);
    drop(store);
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).unwrap();
    let restored_cluster = directory.root.join("v6-cold-restored");
    copy_stopped_knowledge_fixture(&cold, &restored_cluster);
    let credential = BootstrapCredential::from_secret(secret).unwrap();
    let mut restored = PostgresProcessManager::new(&runtime, &restored_cluster, credential).unwrap();
    restored.start().expect("start an isolated copy of the stopped v6 files");
    let catalog = restored.database_catalog().unwrap();
    assert_eq!(catalog.migration_status(&targets[0], &v6).unwrap().current_version, 6);
    let mut inspect = catalog.connect(&targets[0]).unwrap();
    assert_eq!(inspect.query_one("SELECT content FROM yichen_xingshi.temporary_knowledge_records
        WHERE workspace_id=$1 AND knowledge_id='source-v7'", &[&workspace]).unwrap().get::<_, String>(0),
        "The only historical body marker");
    assert!(inspect.query_one("SELECT to_regclass('yichen_xingshi.formal_knowledge_records') IS NULL", &[])
        .unwrap().get::<_, bool>(0));
    drop(inspect);
    restored.stop(yichen_runtime::StopReason::ApplicationShutdown).unwrap();
    println!("knowledge persistence: v6, v7, v8; validated PG preflights {before_v7}, {before_v8}; \
        v6 physical restore, v6/v7/v8 logical readback, v8 process restart; \
        clean v8 anchor {} and delta {} ({} changes)", initial.segment_id, delta.segment_id, delta.manifest.change_count);
}

fn copy_stopped_knowledge_fixture(source: &Path, destination: &Path) {
    fs::create_dir(destination).expect("new isolated PG directory");
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let entry_path = entry.path();
        let metadata = fs::symlink_metadata(&entry_path).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(metadata.file_attributes() & 0x400, 0, "no reparse points in PG fixture");
        }
        assert!(!metadata.file_type().is_symlink(), "no links in PG fixture");
        let target = destination.join(entry.file_name());
        if metadata.is_dir() {
            copy_stopped_knowledge_fixture(&entry_path, &target);
        } else {
            assert!(metadata.is_file(), "only ordinary PG files can be copied");
            fs::copy(&entry_path, &target).unwrap();
        }
    }
}

#[test]
#[ignore = "requires prepared PostgreSQL runtime; creates only a nonce-named isolated synthetic cluster"]
fn calibration_v6_preserves_v4_v5_restore_and_rejects_unrelated_schema_drift() {
    use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, MigrationDefinition,
        MigrationModuleId, MigrationSet, PostgresBackupService, PostgresClusterInitializer,
        PostgresProcessManager, WorkspaceDatabaseKey};
    use crate::{FormalMemoryM01PageRequest, OrganizerWriteLeaseRequest, OrganizerWriteScope,
        PostgresXingshiFormalStore};

    let directory = PayloadFixtureDirectory::new();
    let id = unique_test_id();
    let workspace = format!("calibration-{}", &id[..32]);
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = directory.root.join("cluster");
    let credential = BootstrapCredential::from_secret(sha256_bytes(id.as_bytes())).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("new isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("isolated PostgreSQL only");
    let catalog = manager.database_catalog().expect("catalog");
    let keys = [WorkspaceDatabaseKey::new(id[..32].to_owned()).expect("source key"),
        WorkspaceDatabaseKey::new(id[32..].to_owned()).expect("v4 restore key"),
        WorkspaceDatabaseKey::new(sha256_bytes(format!("target:{id}").as_bytes())[..32].to_owned())
            .expect("v5 restore key")];
    for key in &keys {
        catalog.ensure_workspace_database(key).expect("isolated fixture database");
    }
    let targets = keys.iter().map(DatabaseTarget::workspace).collect::<Vec<_>>();
    let migrations = crate::xingshi_formal_migration_set().expect("current migration definitions");
    let historical = |version: usize| MigrationSet::new(
        MigrationModuleId::new("yichen.xingshi.formal").expect("formal module"),
        migrations.migrations()[..version].to_vec(),
    ).expect("immutable historical migration prefix");
    for target in &targets {
        catalog.apply_migrations(target, &yichen_jobs::job_migration_set().expect("jobs schema"))
            .expect("isolated jobs schema");
    }
    catalog.apply_migrations(&targets[0], &historical(4)).expect("actual v4 schema");
    // Governance's root binding references the formal person-identity registry.
    catalog.apply_migrations(&targets[0], &crate::beichen_governance_migration_set().expect("governance schema"))
        .expect("isolated governance schema after its formal prerequisites");
    let mut source = catalog.connect(&targets[0]).expect("source inspection");
    source.execute("INSERT INTO yichen_xingshi.formal_settings
        (workspace_id,enabled,timezone_name,binding_profile_id,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,false,'UTC',$2,1,1,1)",
        &[&workspace, &crate::XINGSHI_FORMAL_BINDING_PROFILE_ID]).expect("saved local settings");
    source.execute("INSERT INTO yichen_xingshi.temporary_knowledge_records
        (workspace_id,knowledge_id,content,source_refs_json,recorded_at_unix_ms,write_lease_id,
         created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,'preserved-knowledge','saved knowledge','[\"memory:original\"]',1,'synthetic-lease',1,1)",
        &[&workspace]).expect("saved pre-v6 knowledge");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&targets[0]).expect("source store"));
    store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
        workspace_id: workspace.clone(), lease_id: "calibration-lease".to_owned(),
        holder_id: "calibration-test".to_owned(), scope: OrganizerWriteScope::FormalMemory,
        lease_duration_ms: 30_000, now_unix_ms: 1,
    }).expect("synthetic ingest lease");
    let memory = store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
        workspace_id: workspace.clone(), write_lease_id: "calibration-lease".to_owned(),
        source_cursor: 0, next_source_cursor: 1, source_high_watermark: 1,
        entries: vec![synthetic_m01_entry(&id, 1, "saved pre-v6 memory")], ingested_at_unix_ms: 2,
    }).expect("actual saved v4 memory");
    drop(store);
    let backups = directory.root.join("snapshots");
    let v4 = calibration_historical_backup_fixture(&mut source, &backups, &workspace, 4);
    catalog.apply_migrations(&targets[0], &historical(5)).expect("actual v4 to v5 payload migration");
    let v5 = calibration_historical_backup_fixture(&mut source, &backups, &workspace, 5);
    let historical_ledger = source.query("SELECT version,checksum::text FROM yichen_runtime.schema_migrations
        WHERE module_name='yichen.xingshi.formal' ORDER BY version", &[]).expect("real v1-v5 ledger")
        .iter().map(|row| (row.get::<_, i32>(0), row.get::<_, String>(1))).collect::<Vec<_>>();

    let mut interrupted_definitions = migrations.migrations()[..5].to_vec();
    interrupted_definitions.push(MigrationDefinition::new(6,
        format!("{}\nSELECT 1 / 0;", include_str!("formal_chain_calibration_v6.sql")))
        .expect("synthetic failed v6 definition"));
    let interrupted = MigrationSet::new(MigrationModuleId::new("yichen.xingshi.formal").expect("module"),
        interrupted_definitions).expect("synthetic pending-v6 failure set");
    assert!(catalog.apply_migrations(&targets[0], &interrupted).is_err());
    let v6_migrations = historical(6);
    assert_eq!(catalog.migration_status(&targets[0], &v6_migrations).expect("failed v6 remains pending")
        .pending_versions, vec![6]);
    assert_eq!(v5.2.postgres_schema_fingerprint_sha256,
        postgres_schema_fingerprint_for_memory_version_sha256(&mut source, 5)
            .expect("failed migration atomically restored checks, index and ledger"));
    let upgrade = PostgresBackupService::new(&catalog, &directory.root.join("migration-preflight"), "calibration-v6-test")
        .expect("standard migration backup service")
        .apply_migrations_with_backup(&targets[0], &v6_migrations).expect("standard backup plus atomic v6");
    upgrade.backup.validate_integrity().expect("verified saved migration-preflight backup");
    assert_eq!(upgrade.migration.previous_version, 5);
    assert_eq!(upgrade.migration.current_version, 6);
    assert_eq!(upgrade.migration.applied_versions, vec![6]);
    let migrated_ledger = source.query("SELECT version,checksum::text FROM yichen_runtime.schema_migrations
        WHERE module_name='yichen.xingshi.formal' AND version <= 5 ORDER BY version", &[])
        .expect("preserved real ledger").iter()
        .map(|row| (row.get::<_, i32>(0), row.get::<_, String>(1))).collect::<Vec<_>>();
    assert_eq!(historical_ledger, migrated_ledger);
    catalog.apply_migrations(&targets[0], &migrations).expect("additive knowledge migration");
    for historical_snapshot in [&v4, &v5] {
        assert_eq!(historical_snapshot.2.postgres_schema_fingerprint_sha256,
            postgres_schema_fingerprint_for_memory_version_sha256(&mut source,
                historical_snapshot.2.postgres_migration_version).expect("exact historical schema projection"));
    }
    let current_fingerprint = postgres_schema_fingerprint_sha256(&mut source).expect("actual migrated schema");
    for target in &targets[1..] {
        catalog.apply_migrations(target, &migrations).expect("fresh installation");
        catalog.apply_migrations(target, &crate::beichen_governance_migration_set().expect("governance schema"))
            .expect("fresh governance schema after its formal prerequisites");
        let mut inspect = catalog.connect(target).expect("fresh inspection");
        assert_eq!(current_fingerprint, postgres_schema_fingerprint_sha256(&mut inspect)
            .expect("fresh and upgraded schemas are isomorphic"));
        let table_count: i64 = inspect.query_one("SELECT count(*) FROM pg_class AS relation
            JOIN pg_namespace AS namespace ON namespace.oid=relation.relnamespace
            WHERE namespace.nspname='yichen_xingshi' AND relation.relkind IN ('r','p')
              AND NOT relation.relispartition", &[]).expect("physical table inventory").get(0);
        assert_eq!(table_count, 61);
    }

    for (target, (backup, expected_manifest_sha256, manifest)) in targets[1..].iter().zip([v4, v5]) {
        let mut inspect = catalog.connect(target).expect("restore inspection");
        let service = XingshiJsonlBackupService::new(catalog.connect(target).expect("restore service connection"),
            &backups, "calibration-v6-test").expect("actual offline restore service");
        let request = XingshiOfflineRestoreRequest {
            restore_id: format!("calibration-restore-v{}", manifest.postgres_migration_version), backup,
            expected_manifest_sha256, offline_fence_id: "isolated-worker-offline".to_owned(),
            mode: XingshiRestoreMode::RequireEmpty, restored_at_unix_ms: 3,
        };
        if manifest.postgres_migration_version == 5 {
            for (add, remove) in [
                ("ALTER TABLE yichen_xingshi.temporary_knowledge_records ADD CONSTRAINT calibration_unrelated_check CHECK (revision > 0)",
                 "ALTER TABLE yichen_xingshi.temporary_knowledge_records DROP CONSTRAINT calibration_unrelated_check"),
                ("CREATE INDEX calibration_unrelated_index ON yichen_xingshi.temporary_knowledge_records (workspace_id, knowledge_id)",
                 "DROP INDEX yichen_xingshi.calibration_unrelated_index"),
                ("ALTER TABLE yichen_xingshi.temporary_knowledge_records DROP CONSTRAINT temporary_knowledge_records_source_refs_json_check,
                    ADD CONSTRAINT temporary_knowledge_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0)",
                 "ALTER TABLE yichen_xingshi.temporary_knowledge_records DROP CONSTRAINT temporary_knowledge_records_source_refs_json_check,
                    ADD CONSTRAINT temporary_knowledge_records_source_refs_json_check CHECK (jsonb_typeof(source_refs_json) = 'array'::text)"),
                ("DROP INDEX yichen_xingshi.xingshi_formal_memory_history_start_idx",
                 "CREATE INDEX xingshi_formal_memory_history_start_idx ON yichen_xingshi.formal_memory_records (workspace_id, history_generation, experienced_at_unix_ms, memory_id)"),
            ] {
                inspect.batch_execute(add).expect("explicit isolated schema-drift fixture");
                let failure = service.restore_backup_offline(request.clone()).expect_err("schema drift must fail closed");
                assert_eq!(failure.kind(), XingshiFormalErrorKind::BackupIntegrity);
                let rows: i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.temporary_knowledge_records", &[])
                    .expect("drift rejected before importing any row").get(0);
                assert_eq!(rows, 0);
                inspect.batch_execute(remove).expect("remove only the owned drift fixture");
            }
        }
        let receipt = service.restore_backup_offline(request).expect("real historical snapshot restores into current schema");
        assert_eq!(receipt.restored_row_counts["temporary_knowledge_records"], 1);
        assert_eq!(receipt.restored_row_counts["formal_memory_records"], 1);
        assert!(receipt.restored_row_error_counts.values().all(|count| *count == 0));
        let knowledge = inspect.query_one("SELECT content,source_refs_json FROM yichen_xingshi.temporary_knowledge_records
            WHERE workspace_id=$1 AND knowledge_id='preserved-knowledge'", &[&workspace]).expect("restored saved knowledge");
        assert_eq!(knowledge.get::<_, String>(0), "saved knowledge");
        assert_eq!(knowledge.get::<_, Value>(1), json!(["memory:original"]));
        let restored_memory: String = inspect.query_one("SELECT content FROM yichen_xingshi.formal_memory_records_logical
            WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, &memory.canonical_memory_ids[0]])
            .expect("historical logical memory restored through current storage").get(0);
        assert_eq!(restored_memory, "saved pre-v6 memory");
        assert_eq!(current_fingerprint, postgres_schema_fingerprint_sha256(&mut inspect).expect("restore did not modify schema"));
    }
    source.execute("UPDATE yichen_xingshi.temporary_knowledge_records SET source_refs_json='[]'
        WHERE workspace_id=$1", &[&workspace]).expect("v6 accepts an empty non-event source array");
    let invalid = source.execute("UPDATE yichen_xingshi.temporary_knowledge_records SET source_refs_json='{}'
        WHERE workspace_id=$1", &[&workspace]).expect_err("v6 still rejects non-array sources");
    assert_eq!(invalid.as_db_error().expect("check violation").constraint(),
        Some("temporary_knowledge_records_source_refs_json_check"));
    let event = source.execute("INSERT INTO yichen_xingshi.event_records
        (workspace_id,record_id,summary,occurred_week,source_refs_json,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,'event-empty-source','meaningful event','2026-W42','[]',1,1,1)", &[&workspace])
        .expect_err("events still require a source");
    assert_eq!(event.as_db_error().expect("event check violation").constraint(), Some("event_records_source_refs_json_check"));
    drop(source);
    drop(catalog);
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).expect("stop only the isolated fixture");
}

fn incremental_manifest(schema_version: u32, sha256: String) -> XingshiIncrementalBackupManifest {
    XingshiIncrementalBackupManifest {
        schema_version, segment_id: "xdelta_synthetic".to_owned(), workspace_id: "synthetic".to_owned(),
        run_id: "synthetic-run".to_owned(), period_key: "2026-10".to_owned(),
        baseline_backup_id: "xbackup_synthetic".to_owned(), baseline_manifest_sha256: "a".repeat(64),
        baseline_change_ledger_high_watermark: 0, previous_segment_id: None,
        first_change_seq: 1, last_change_seq: 1, change_count: 1,
        changes_sha256: sha256, created_at_unix_ms: 1, changes_layout: None,
    }
}

#[test]
fn incremental_v1_inline_and_v2_chunked_share_one_logical_change_identity() {
    let directory = PayloadFixtureDirectory::new();
    let mut change = json!({
        "change_seq": 1, "table_name": "formal_memory_records", "operation": "update",
        "row_key": "synthetic-key", "row": {"revision": 7, "content": "short"},
        "changed_at_unix_ms": 1,
    });
    let mut legacy = canonical_value_bytes(&change).expect("v1 change bytes");
    legacy.push(b'\n');
    fs::write(directory.root.join("changes.jsonl"), &legacy).expect("v1 fixture");
    let old_manifest = incremental_manifest(1, sha256_bytes(&legacy));
    let mut count = 0;
    stream_verified_incremental_changes(&directory.root, &old_manifest, |entry| {
        assert_eq!(entry.change_seq, 1);
        assert_eq!(entry.row["revision"], 7);
        count += 1;
        Ok(())
    }).expect("legacy v1 read");
    assert_eq!(count, 1);

    let text = "x".repeat(MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES + 65_537);
    change["row"]["content"] = json!(text);
    let mut file = File::create(directory.root.join("changes.jsonl")).expect("v2 fixture");
    let mut digest = Sha256::new();
    let mut byte_count = 0;
    let physical = write_chunked_backup_value(&mut file, &mut digest, &mut byte_count,
        "00000000000000000001", &change).expect("same bounded row_chunk codec");
    file.sync_all().expect("durable test file");
    drop(file);
    assert!(physical >= 2);
    let sha256 = format!("{:x}", digest.finalize());
    let mut manifest = incremental_manifest(2, sha256.clone());
    manifest.changes_layout = Some(XingshiBackupTableManifest {
        table_name: "incremental_changes".to_owned(), file_name: "changes.jsonl".to_owned(),
        logical_row_count: 1, physical_entry_count: physical, byte_count, sha256,
        first_key: Some("00000000000000000001".to_owned()),
        last_key: Some("00000000000000000001".to_owned()),
    });
    count = 0;
    stream_verified_incremental_changes(&directory.root, &manifest, |entry| {
        assert_eq!(entry.change_seq, 1);
        assert_eq!(entry.row_key, "synthetic-key");
        assert_eq!(entry.row["revision"], 7);
        assert_eq!(entry.row["content"], text);
        count += 1;
        Ok(())
    }).expect("complete v2 reconstruction");
    assert_eq!(count, 1);
    let mut incomplete = manifest.clone();
    incomplete.changes_layout.as_mut().expect("layout").physical_entry_count += 1;
    assert!(stream_verified_incremental_changes(&directory.root, &incomplete, |_| Ok(())).is_err());
    let mut wrong_hash = manifest;
    wrong_hash.changes_sha256 = "0".repeat(64);
    assert!(stream_verified_incremental_changes(&directory.root, &wrong_hash, |_| Ok(())).is_err());
}

fn synthetic_m01_entry(id: &str, sequence: u64, text: &str) -> crate::FormalMemoryM01PageEntry {
    let information_id = format!("synthetic-{id}-{sequence}");
    let mut snapshot = json!({
        "schema_name": "beichen.final_standard_information", "schema_version": "1.0",
        "information_id": information_id, "category": "human_message", "direction": "inbound",
        "received_at": "2026-08-27T00:00:00Z", "sent_at": null, "observed_at": null,
        "experience_order": sequence,
        "path": {"ingress_domain": "external_channel", "stable_endpoint": "synthetic.endpoint",
            "activity_scope": format!("synthetic:{id}")},
        "actor": {"kind": "human", "channel_account_id": format!("synthetic-actor-{id}")},
        "target": {"kind": "direct_session", "target_id": format!("synthetic-target-{id}"),
            "thread_id": format!("synthetic-thread-{id}")},
        "audience": {"visibility": "direct", "channel_account_ids": []},
        "content": [{"kind": "text", "part_id": "synthetic-text", "text": text}], "relations": [],
        "identity": {"status": "resolved", "revision": "synthetic-identity-v1", "evidence": []},
        "governance": {"status": "resolved", "revision": "synthetic-governance-v1", "evidence": [],
            "administrative_identity": false},
        "completeness": {"status": "complete", "reasons": []},
        "runtime": {"run_id": format!("synthetic-run-{id}")},
        "source_proof": {"adapter": "synthetic-test", "connector_id": "synthetic-connector",
            "external_message_id": format!("synthetic-event-{id}-{sequence}")},
        "raw_evidence": {"status": "durable", "sha256": sha256_bytes(text.as_bytes()),
            "reference": format!("synthetic-evidence-{id}-{sequence}")},
        "source_revision": "synthetic-v1",
    });
    let final_hash = sha256_bytes(&canonical_value_bytes(&snapshot).expect("synthetic source bytes"));
    snapshot["final_hash"] = json!(final_hash);
    crate::FormalMemoryM01PageEntry {
        origin_m01_seq: sequence, information_id, final_hash,
        journal_content_hash: sha256_bytes(format!("synthetic-journal-{id}-{sequence}").as_bytes()),
        inline_snapshot: snapshot,
    }
}

pub(super) fn maximum_native_source_entry(
    id: &str,
    sequence: u64,
    source_bytes: usize,
) -> (crate::FormalMemoryM01PageEntry, String) {
    let prototype = synthetic_m01_entry(id, sequence, "x");
    let overhead = canonical_value_bytes(&prototype.inline_snapshot).expect("source prototype").len() - 1;
    let prefix = "\u{4e2d}\u{1f642}";
    let tail = format!("R7_MAXIMUM_NATIVE_TAIL_{sequence}_\u{6613}\u{1f642}");
    let body_bytes = source_bytes.checked_sub(overhead).expect("source wrapper fits");
    let entropy_bytes = body_bytes.checked_sub(prefix.len() + tail.len()).expect("tail fits");
    let alphabet = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
    let mut text = String::with_capacity(body_bytes);
    text.push_str(prefix);
    let mut state = 0x49c6_a123_a42e_015d_u64;
    for _ in 0..entropy_bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        text.push(alphabet[(state % alphabet.len() as u64) as usize] as char);
    }
    text.push_str(&tail);
    assert_eq!(text.len(), body_bytes);
    let entry = synthetic_m01_entry(id, sequence, &text);
    assert_eq!(canonical_value_bytes(&entry.inline_snapshot).expect("complete source bytes").len(), source_bytes);
    (entry, text)
}

#[test]
#[ignore = "requires prepared PostgreSQL runtime; creates only a nonce-named isolated synthetic cluster"]
fn segmented_memory_pg_round_trip_rejects_corruption_and_preserves_source_identity() {
    use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, MigrationModuleId, MigrationSet,
        PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey};
    use crate::{FormalMemoryM01PageRequest, OrganizerWriteLeaseRequest, OrganizerWriteScope,
        PostgresXingshiFormalStore, RuntimeBusinessGetRequest, RuntimeBusinessQueryRequest};

    let directory = PayloadFixtureDirectory::new();
    let id = unique_test_id();
    let workspace = format!("workspace-{}", &id[..32]);
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = directory.root.join("cluster");
    let credential = BootstrapCredential::from_secret(sha256_bytes(id.as_bytes())).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("new isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("isolated PostgreSQL only");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new(id[..32].to_owned()).expect("nonce workspace key");
    catalog.ensure_workspace_database(&key).expect("isolated database");
    let target = DatabaseTarget::workspace(&key);
    let migrations = crate::xingshi_formal_migration_set().expect("migrations");
    let v4 = MigrationSet::new(MigrationModuleId::new("yichen.xingshi.formal").expect("module"),
        migrations.migrations()[..4].to_vec()).expect("unchanged legacy migrations");
    catalog.apply_migrations(&target, &v4).expect("legacy schema");
    catalog.apply_migrations(&target, &crate::beichen_governance_migration_set().expect("governance schema"))
        .expect("empty governance schema only");
    let mut inspect = catalog.connect(&target).expect("synthetic inspection connection");
    let old_schema = postgres_schema_fingerprint_for_memory_version_sha256(&mut inspect, 4)
        .expect("actual pre-migration v4 fingerprint");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as u64;
    inspect.execute("INSERT INTO yichen_xingshi.formal_settings
        (workspace_id,enabled,timezone_name,binding_profile_id,revision,created_at_unix_ms,updated_at_unix_ms)
        VALUES ($1,false,'UTC',$2,1,$3,$3)",
        &[&workspace, &crate::XINGSHI_FORMAL_BINDING_PROFILE_ID, &(now as i64)]).expect("synthetic settings");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("isolated store"));
    let lease = format!("lease-{}", &id[..32]);
    store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
        workspace_id: workspace.clone(), lease_id: lease.clone(), holder_id: format!("test-{}", &id[..32]),
        scope: OrganizerWriteScope::FormalMemory, lease_duration_ms: 30_000, now_unix_ms: now,
    }).expect("synthetic ingest lease");
    let old_text = "\u{6613}".repeat(65_536);
    let old_entry = synthetic_m01_entry(&id, 1, &old_text);
    let page = |cursor, entries: Vec<crate::FormalMemoryM01PageEntry>| FormalMemoryM01PageRequest {
        workspace_id: workspace.clone(), write_lease_id: lease.clone(), source_cursor: cursor,
        next_source_cursor: cursor + entries.len() as u64, source_high_watermark: cursor + entries.len() as u64,
        entries, ingested_at_unix_ms: now + 1,
    };
    let old_receipt = store.ingest_formal_memory_page(page(0, vec![old_entry])).expect("legal old inline record");
    let old_id = &old_receipt.canonical_memory_ids[0];
    let old_row: Value = inspect.query_one("SELECT to_jsonb(memory) FROM yichen_xingshi.formal_memory_records AS memory
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, old_id]).expect("v4 inline row").get(0);
    assert!(old_row.get("payload_storage").is_none());
    let initial_revision = old_row["revision"].as_u64().expect("actual initial revision token");
    let initial_revision_i64 = initial_revision as i64;
    let history_before: Option<i64> = inspect.query_opt("SELECT maintenance_revision
        FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1", &[&workspace])
        .expect("legacy maintenance fence").map(|row| row.get(0));
    if let Err(error) = catalog.apply_migrations(&target, &migrations) {
        // The runtime's public error intentionally omits database messages.
        // Replay only inside this owned fixture, with the same timeout and a
        // rollback, to expose the statement/SQLSTATE behind a failed gate.
        let mut diagnostic = inspect.transaction().expect("isolated failed-migration diagnostic");
        diagnostic.batch_execute("SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='0';")
            .expect("unchanged migration timeout contract");
        let cause = diagnostic.batch_execute(include_str!("formal_memory_payload_v5.sql"));
        panic!("forward v5 segmentation: {error:?}; actual SQL cause: {cause:?}");
    }
    catalog.apply_migrations(&target, &yichen_jobs::job_migration_set().expect("jobs migrations"))
        .expect("isolated framework queue schema for atomic manual gate");
    assert_eq!(old_schema, postgres_schema_fingerprint_for_memory_version_sha256(&mut inspect, 4)
        .expect("exact v4 schema compatibility projection"));
    let history_after: Option<i64> = inspect.query_opt("SELECT maintenance_revision
        FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1", &[&workspace])
        .expect("physical rewrite does not advance history").map(|row| row.get(0));
    assert_eq!(history_before, history_after);
    let migrated = inspect.query_one("SELECT payload_storage,revision,content FROM yichen_xingshi.formal_memory_records_logical
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, old_id]).expect("verified logical row");
    assert_eq!(migrated.get::<_, String>(0), "segmented");
    assert_eq!(migrated.get::<_, i64>(1), initial_revision_i64);
    assert_eq!(migrated.get::<_, String>(2), old_text);

    // Restore the old inline logical row through the real current row importer.
    let mut restore = inspect.transaction().expect("synthetic restore transaction");
    let metadata = load_restore_table_metadata(&mut restore, "formal_memory_records").expect("metadata");
    restore.execute("DELETE FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&workspace, old_id]).expect("replace only fixture row");
    apply_restore_row(&mut restore, "formal_memory_records", &metadata, "snapshot", &old_row, true, 4)
        .expect("v4 inline restore atomically re-segments");
    restore.commit().expect("synthetic restore commit");

    let mut entries = Vec::new();
    for character in ["x", "\u{6613}", "\u{1f642}"] {
        for count in [65_535, 65_536, 65_537] {
            entries.push(synthetic_m01_entry(&id, entries.len() as u64 + 2, &character.repeat(count)));
        }
    }
    let last = entries.last_mut().expect("last case");
    let tail = format!("tail-evidence-{id}");
    let complete_text = format!("{}{tail}", "\u{1f642}".repeat(65_537));
    *last = synthetic_m01_entry(&id, 10, &complete_text);
    let committed = store.ingest_formal_memory_page(page(1, entries.clone())).expect("all character/byte boundaries");
    assert_eq!(committed.inserted_count, 9);
    assert_eq!(committed.highest_contiguous_origin_m01_seq, 10);
    let memory_id = committed.canonical_memory_ids.last().expect("one logical last identity");
    let repeated = store.ingest_formal_memory_page(page(1, entries)).expect("idempotent full page replay");
    assert_eq!(repeated.inserted_count, 0);
    assert_eq!(repeated.duplicate_count, 9);
    assert_eq!(repeated.canonical_memory_ids, committed.canonical_memory_ids);

    let start = chrono::DateTime::parse_from_rfc3339("2026-08-27T00:00:00Z")
        .expect("synthetic UTC day").timestamp_millis() as u64;
    let run = store.claim_period(crate::ClaimPeriodRequest {
        source_selection: None, run_id: format!("synthetic-source-run-{}", &id[..32]),
        job_id: format!("synthetic-source-job-{}", &id[..32]), workspace_id: workspace.clone(),
        task_kind: crate::FormalTaskKind::DailyEvent, period_key: "2026-08-27".to_owned(),
        trigger_kind: "scheduled".to_owned(), timezone_name: "UTC".to_owned(),
        window_start_unix_ms: start, window_end_exclusive_unix_ms: start + 86_400_000,
        graph_id: "synthetic-source-graph".to_owned(), graph_hash: "a".repeat(64),
        binding_version: 1, prompt_bundle_hash: "b".repeat(64), output_contract_version: 1,
        route: json!({"channel_id":"synthetic","model_id":"test","generation":1}),
        supersession_kind: None, supersedes_run_id: None, source_fingerprint_sha256: None,
        now_unix_ms: now,
    }).expect("claim only synthetic frozen-source owner").run;
    let business = crate::PostgresHostBusinessBundleService::new(catalog.connect(&target).expect("frozen-source connection"));
    let frozen = business.freeze_formal_memory_source_bundle(&run.run_id).expect("actual logical source freeze");
    assert_eq!(frozen.organizer_input_manifest.members.len(), 10);
    let member = frozen.organizer_input_manifest.members.last().expect("full last source member");
    assert_eq!(member.canonical_memory_id, memory_id.as_str());
    assert_eq!(member.organizer_input.zones.body_parts[0]["text"], complete_text);
    assert_eq!(member.organizer_input.final_standard_information["content"][0]["text"], complete_text);
    assert_eq!(business.freeze_formal_memory_source_bundle(&run.run_id).expect("verified frozen source reload"), frozen);
    drop(business);

    let found = store.query_business(&RuntimeBusinessQueryRequest {
        workspace_id: workspace.clone(), dataset: "formal_memory".to_owned(), query_text: Some(tail),
        organization_id: None, activity_scope: None, limit: 10, offset: 0, max_output_bytes: 40_960,
    }).expect("keyword finds the tail beyond every physical preview");
    assert_eq!(found["records"].as_array().expect("records").len(), 1);
    assert_eq!(found["records"][0]["record_id"], memory_id.as_str());
    let mut text = String::new();
    let mut offset = 0;
    loop {
        let chunk = store.get_business_chunk(&RuntimeBusinessGetRequest {
            workspace_id: workspace.clone(), dataset: "formal_memory".to_owned(), record_id: memory_id.clone(),
            revision: initial_revision, byte_offset: offset, max_output_bytes: 32_768,
        }).expect("explicit exact UTF-8 page");
        text.push_str(chunk["chunk_text"].as_str().expect("chunk"));
        match chunk["next_offset"].as_u64() { Some(next) => offset = next, None => break }
    }
    let reconstructed: Value = serde_json::from_str(&text).expect("complete logical JSON");
    assert_eq!(reconstructed["content"], complete_text);
    assert_eq!(reconstructed["body_parts"][0]["text"], complete_text);
    assert_eq!(reconstructed["final_standard_information"]["content"][0]["text"], complete_text);
    for table in ["formal_memory_records", "formal_memory_organizer_inputs", "backup_change_ledger", "formal_memory_payload_segments"] {
        let maximum: i32 = inspect.query_one(&format!("SELECT COALESCE(max(octet_length(row_to_json(row)::text)),0)
            FROM yichen_xingshi.{table} AS row WHERE workspace_id=$1"), &[&workspace]).expect("physical record bytes").get(0);
        assert!(maximum as usize <= crate::model::MAX_FORMAL_MEMORY_PHYSICAL_ROW_BYTES, "{table}: {maximum}");
    }
    let manifest: Value = inspect.query_one("SELECT payload_manifest_json FROM yichen_xingshi.formal_memory_records
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id]).expect("manifest").get(0);
    assert!(manifest["segment_count"].as_u64().expect("count") >= 3);
    let mut wrong_revision = manifest.clone();
    wrong_revision["payload_revision"] = json!(initial_revision + 1);
    let error = inspect.query_one("SELECT yichen_xingshi.read_formal_memory_payload($1,$2,'record',$3,$4)",
        &[&workspace, memory_id, &initial_revision_i64, &wrong_revision]).expect_err("wrong manifest version rejected");
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("XX001"));

    let piece = inspect.query_one("SELECT payload,byte_offset,payload_sha256 FROM yichen_xingshi.formal_memory_payload_segments
        WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='record' AND payload_revision=$3 AND segment_index=1",
        &[&workspace, memory_id, &initial_revision_i64]).expect("middle segment");
    let saved_payload: Vec<u8> = piece.get(0);
    let saved_offset: i64 = piece.get(1);
    let saved_hash: String = piece.get(2);
    let duplicate = inspect.execute("INSERT INTO yichen_xingshi.formal_memory_payload_segments
        SELECT * FROM yichen_xingshi.formal_memory_payload_segments WHERE workspace_id=$1 AND canonical_memory_id=$2
          AND payload_kind='record' AND payload_revision=$3 AND segment_index=1", &[&workspace, memory_id, &initial_revision_i64])
        .expect_err("duplicate physical ordinal rejected");
    assert_eq!(duplicate.code().map(postgres::error::SqlState::code), Some("23505"));

    // The physical prefix and empty placeholders are values, not write intent.
    let mut explicit = inspect.transaction().expect("explicit logical replacement fixture");
    let prefix: String = explicit.query_one("SELECT content FROM yichen_xingshi.formal_memory_records
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id]).expect("physical prefix").get(0);
    explicit.execute("UPDATE yichen_xingshi.formal_memory_records
        SET content=$3,context_json='{}',source_refs_json='[]',body_parts_json='[{}]',
            payload_write_fields=ARRAY['content','context_json','source_refs_json','body_parts_json']::text[]
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id, &prefix])
        .expect("explicit prefix and clear writes are not guessed unchanged");
    let changed = explicit.query_one("SELECT content,context_json,source_refs_json,body_parts_json,
        final_standard_information_json #>> '{content,0,text}',payload_write_fields
        FROM yichen_xingshi.formal_memory_records_logical WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&workspace, memory_id]).expect("exact explicit replacements");
    assert_eq!(changed.get::<_, String>(0), prefix);
    assert_eq!(changed.get::<_, Value>(1), json!({}));
    assert_eq!(changed.get::<_, Value>(2), json!([]));
    assert_eq!(changed.get::<_, Value>(3), json!([{}]));
    assert_eq!(changed.get::<_, String>(4), complete_text);
    assert!(changed.get::<_, Vec<String>>(5).is_empty());
    explicit.rollback().expect("restore synthetic logical fixture");

    let mut no_intent = inspect.transaction().expect("missing write intent fixture");
    let error = no_intent.execute("UPDATE yichen_xingshi.formal_memory_records SET content='replacement'
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id])
        .expect_err("undeclared logical replacement cannot become preview-derived content");
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("22023"));
    no_intent.rollback().expect("missing intent rollback");

    let mut status_only = inspect.transaction().expect("status-only preservation fixture");
    status_only.execute("UPDATE yichen_xingshi.formal_memory_records SET importance=0.25
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id])
        .expect("raw non-payload update keeps complete old logical bytes");
    assert_eq!(status_only.query_one("SELECT content FROM yichen_xingshi.formal_memory_records_logical
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id])
        .expect("preserved full body").get::<_, String>(0), complete_text);
    status_only.rollback().expect("raw status fixture rollback");

    let mut empty_input = inspect.transaction().expect("explicit invalid input fixture");
    let error = empty_input.execute("UPDATE yichen_xingshi.formal_memory_organizer_inputs
        SET organizer_input_json='{}',payload_write_fields=ARRAY['organizer_input_json']::text[]
        WHERE workspace_id=$1 AND canonical_memory_id=$2 AND input_revision=$3", &[&workspace, memory_id, &initial_revision_i64])
        .expect_err("explicit empty input is invalid, never restored old input and reported success");
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("XX001"));
    empty_input.rollback().expect("empty input rollback");

    let full_restore: Value = inspect.query_one("SELECT to_jsonb(memory) ||
        jsonb_build_object('payload_storage','inline','payload_manifest_json',NULL)
        FROM yichen_xingshi.formal_memory_records_logical AS memory
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id])
        .expect("verified logical replacement row").get(0);
    let mut replace_corrupt = inspect.transaction().expect("full verified restore fixture");
    replace_corrupt.execute("DELETE FROM yichen_xingshi.formal_memory_payload_segments
        WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='record'
          AND payload_revision=$3 AND segment_index=1", &[&workspace, memory_id, &initial_revision_i64]).expect("missing old segment only in fixture");
    let metadata = load_restore_table_metadata(&mut replace_corrupt, "formal_memory_records").expect("restore metadata");
    apply_restore_row(&mut replace_corrupt, "formal_memory_records", &metadata, "update", &full_restore, true,
        XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION)
        .expect("full verified intent restores an existing corrupted segmented row without preview upsert");
    assert!(replace_corrupt.query_one("SELECT yichen_xingshi.assert_current_formal_memory_payload($1,$2)",
        &[&workspace, memory_id]).expect("restored full closure").get::<_, bool>(0));
    replace_corrupt.rollback().expect("restore repair fixture rollback");

    inspect.execute("DELETE FROM yichen_xingshi.formal_memory_payload_segments WHERE workspace_id=$1 AND canonical_memory_id=$2
        AND payload_kind='record' AND payload_revision=$3 AND segment_index=1", &[&workspace, memory_id, &initial_revision_i64])
        .expect("fault injection only in isolated fixture");
    let retry_entry = synthetic_m01_entry(&id, 10, &complete_text);
    let failed = store.ingest_formal_memory_page(page(9, vec![retry_entry.clone()]))
        .expect_err("missing segment cannot produce a successful idempotent receipt");
    assert_eq!(failed.kind(), crate::XingshiFormalErrorKind::StorageIntegrity);
    assert_eq!(store.formal_memory_m01_watermark(&workspace).expect("watermark"), 10);
    inspect.execute("INSERT INTO yichen_xingshi.formal_memory_payload_segments
        (workspace_id,canonical_memory_id,payload_kind,payload_revision,segment_index,byte_offset,payload,payload_sha256)
        VALUES ($1,$2,'record',$3,1,$4,$5,$6)", &[&workspace, memory_id, &initial_revision_i64, &saved_offset, &saved_payload, &saved_hash])
        .expect("restore exactly the removed test bytes");
    assert_eq!(store.ingest_formal_memory_page(page(9, vec![retry_entry])).expect("recovered replay").duplicate_count, 1);
    let mut faults = inspect.transaction().expect("corruption rollback fixture");
    faults.execute("UPDATE yichen_xingshi.formal_memory_payload_segments SET payload_sha256=$4
        WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='record' AND payload_revision=$3 AND segment_index=1",
        &[&workspace, memory_id, &initial_revision_i64, &"0".repeat(64)]).expect("bad test checksum");
    let error = faults.query_one("SELECT content FROM yichen_xingshi.formal_memory_records_logical
        WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&workspace, memory_id]).expect_err("checksum rejection");
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("XX001"));
    faults.rollback().expect("undo synthetic corruption");

    inspect.batch_execute("CREATE FUNCTION yichen_xingshi.synthetic_abort_payload() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.origin_m01_seq=12 THEN RAISE EXCEPTION 'synthetic middle-page failure' USING ERRCODE='23514';
        END IF; RETURN NEW; END; $$;
        CREATE TRIGGER zz_synthetic_abort_payload BEFORE INSERT ON yichen_xingshi.formal_memory_records
        FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.synthetic_abort_payload();")
        .expect("isolated middle-page transaction fault");
    let failed_page = store.ingest_formal_memory_page(page(10, vec![
        synthetic_m01_entry(&id, 11, &"x".repeat(70_000)),
        synthetic_m01_entry(&id, 12, &"x".repeat(70_000)),
    ]));
    assert!(failed_page.is_err());
    assert_eq!(store.formal_memory_m01_watermark(&workspace).expect("failed page watermark"), 10);
    for table in ["formal_memory_records", "formal_memory_identity_registry", "formal_memory_organizer_inputs"] {
        let count: i64 = inspect.query_one(&format!("SELECT count(*) FROM yichen_xingshi.{table} WHERE workspace_id=$1"),
            &[&workspace]).expect("atomic page row count").get(0);
        assert_eq!(count, 10, "failed page leaked {table}");
    }
    inspect.batch_execute("DROP TRIGGER zz_synthetic_abort_payload ON yichen_xingshi.formal_memory_records;
        DROP FUNCTION yichen_xingshi.synthetic_abort_payload();").expect("remove only synthetic fault");

    // Exercise the existing privileged-maintenance contract with synthetic
    // verified evidence. No real principal or credential is registered.
    let current = store.formal_memory_maintenance_target(&workspace, memory_id).expect("segmented maintenance target");
    let mut zones = current.zones;
    let updated_text = format!("updated:{complete_text}");
    zones.body_parts[0]["text"] = json!(updated_text);
    let request = crate::FormalMemoryMaintenanceRequest {
        workspace_id: workspace.clone(), canonical_memory_id: memory_id.clone(), expected_revision: initial_revision,
        action: crate::FormalMemoryMaintenanceAction::Update, zones: Some(zones),
        reason: "synthetic segmented revision test".to_owned(),
        actor_person_id: format!("person_{}", &id[..32]), now_unix_ms: now + 3,
    };
    let candidate_sha256 = crate::formal_memory_maintenance_candidate_sha256(&request).expect("candidate");
    let maintained = store.maintain_formal_memory(&request, &crate::VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: format!("synthetic-reauth-{}", &id[..32]), actor_person_id: request.actor_person_id.clone(),
        proposal_id: format!("memmaint:{}", &candidate_sha256[..32]), candidate_sha256,
        purpose: crate::FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(), decision: "yes".to_owned(),
        credential_revision: 1, issued_at_unix_ms: now, expires_at_unix_ms: now + 10_000,
        authentication_source: Default::default(),
    }).expect("revision of one segmented logical memory");
    assert_eq!(maintained.receipt.prior_revision, initial_revision);
    assert!(maintained.target.revision > initial_revision);
    assert_eq!(maintained.target.zones.body_parts[0]["text"], updated_text);
    let historical_body: String = inspect.query_one("SELECT organizer_input_json #>> '{zones,body_parts,0,text}'
        FROM yichen_xingshi.formal_memory_organizer_inputs_logical
        WHERE workspace_id=$1 AND canonical_memory_id=$2 AND input_revision=$3", &[&workspace, memory_id, &initial_revision_i64])
        .expect("old frozen organizer revision").get(0);
    assert_eq!(historical_body, complete_text);
    let original_source: String = inspect.query_one("SELECT final_standard_information_json #>> '{content,0,text}'
        FROM yichen_xingshi.formal_memory_records_logical WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&workspace, memory_id]).expect("immutable source after revision").get(0);
    assert_eq!(original_source, complete_text);
    let mut input_fault = inspect.transaction().expect("input offset fault");
    input_fault.execute("UPDATE yichen_xingshi.formal_memory_payload_segments SET byte_offset=byte_offset+1
        WHERE workspace_id=$1 AND canonical_memory_id=$2 AND payload_kind='input'
          AND payload_revision=$3 AND segment_index=1",
        &[&workspace, memory_id, &(maintained.target.revision as i64)]).expect("bad offset only in fixture");
    let error = input_fault.query_one("SELECT yichen_xingshi.assert_current_formal_memory_payload($1,$2)",
        &[&workspace, memory_id]).expect_err("input offset mismatch refuses closure");
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("XX001"));
    input_fault.rollback().expect("undo synthetic input fault");

    let backup_change = inspect.query_one("SELECT change_seq, yichen_xingshi.backup_change_row_logical(ledger)
        FROM yichen_xingshi.backup_change_ledger AS ledger WHERE workspace_id=$1
          AND table_name='formal_memory_records' AND row_json->>'canonical_memory_id'=$2
        ORDER BY change_seq DESC LIMIT 1", &[&workspace, memory_id]).expect("verified complete backup change");
    let backup_seq: i64 = backup_change.get(0);
    let backup_row: Value = backup_change.get(1);
    assert_eq!(backup_row["body_parts_json"][0]["text"], updated_text);
    assert_eq!(backup_row["final_standard_information_json"]["content"][0]["text"], complete_text);
    assert_eq!(backup_row["payload_storage"], "inline");
    let orphan_backups: i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_payload_segments AS segment
        WHERE segment.workspace_id=$1 AND segment.payload_kind='backup' AND NOT EXISTS
          (SELECT 1 FROM yichen_xingshi.backup_change_ledger AS ledger WHERE ledger.workspace_id=segment.workspace_id
           AND ledger.change_seq=segment.payload_revision AND ledger.row_json->>'canonical_memory_id'=segment.canonical_memory_id)",
        &[&workspace]).expect("collapsed ledger segment ownership").get(0);
    assert_eq!(orphan_backups, 0);
    inspect.execute("DELETE FROM yichen_xingshi.backup_change_ledger WHERE workspace_id=$1 AND change_seq=$2",
        &[&workspace, &backup_seq]).expect("purge only one exported synthetic change");
    let remaining: i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_payload_segments
        WHERE workspace_id=$1 AND payload_kind='backup' AND payload_revision=$2", &[&workspace, &backup_seq])
        .expect("derived backup segments cleaned with their ledger owner").get(0);
    assert_eq!(remaining, 0);
    assert!(inspect.query_one("SELECT yichen_xingshi.assert_current_formal_memory_payload($1,$2)",
        &[&workspace, memory_id]).expect("live logical memory unaffected").get::<_, bool>(0));

    // A later failed generation cannot erase the successful receipt of this
    // non-daily period. All runs/receipts below belong only to this nonce DB.
    let manual = |suffix: &str, period: &str| crate::ClaimPeriodRequest {
        source_selection: None, run_id: format!("manual-{suffix}-{}", &id[..32]),
        job_id: format!("manual-job-{suffix}-{}", &id[..32]), workspace_id: workspace.clone(),
        task_kind: crate::FormalTaskKind::WeeklyJournal, period_key: period.to_owned(),
        trigger_kind: "manual".to_owned(), timezone_name: "UTC".to_owned(),
        window_start_unix_ms: crate::journal_period_window_unix_ms(crate::FormalTaskKind::WeeklyJournal, period, "UTC").unwrap().0,
        window_end_exclusive_unix_ms: crate::journal_period_window_unix_ms(crate::FormalTaskKind::WeeklyJournal, period, "UTC").unwrap().1,
        graph_id: "synthetic-manual-graph".to_owned(), graph_hash: "a".repeat(64),
        binding_version: 1, prompt_bundle_hash: "b".repeat(64), output_contract_version: 1,
        route: json!({"channel_id":"synthetic","model_id":"test","generation":1}),
        supersession_kind: None, supersedes_run_id: None, source_fingerprint_sha256: None,
        now_unix_ms: now + 4,
    };
    let completed = store.claim_period(manual("completed", "2026-W35")).expect("first manual period").run;
    inspect.execute("UPDATE yichen_xingshi.formal_runs SET status='completed_noop' WHERE run_id=$1",
        &[&completed.run_id]).expect("synthetic completed owner");
    inspect.execute("INSERT INTO yichen_xingshi.run_receipts
        (receipt_id,run_id,status,barrier_summary_json,commit_ids_json,result_json,result_sha256,completed_at_unix_ms)
        VALUES ($1,$2,'completed_noop','{}','[]','{}',$3,$4)",
        &[&format!("completed-proof-{}", &id[..32]), &completed.run_id, &"a".repeat(64), &(now as i64)])
        .expect("actual persisted successful receipt");
    let mut closure = manual("later-failed", "2026-W35");
    closure.trigger_kind = "scheduled".to_owned();
    let failed = store.claim_period(closure).expect("authoritative scheduled closure supersedes old manual success").run;
    assert_eq!(failed.generation, 2);
    inspect.execute("UPDATE yichen_xingshi.formal_runs SET status='failed' WHERE run_id=$1",
        &[&failed.run_id]).expect("later failed generation fixture");
    let denied = store.claim_period(manual("ordinary-denied", "2026-W35"))
        .expect_err("successful old receipt remains a non-daily manual period gate");
    assert_eq!(denied.diagnostic_code(), "xingshi.manual.period_completed");
    let next = store.claim_period(manual("no-success", "2026-W36")).expect("new period has no success").run;
    inspect.execute("UPDATE yichen_xingshi.formal_runs SET status='failed' WHERE run_id=$1",
        &[&next.run_id]).expect("retryable failure without successful period receipt");
    let retried = store.claim_period(manual("retry", "2026-W36")).expect("terminal failed period can retry without success").run;
    assert_eq!(retried.generation, 2);
    let replay = store.claim_period(manual("same-head-replay", "2026-W36")).expect("same pending head remains existing");
    assert_eq!(replay.disposition, crate::ClaimPeriodDisposition::Existing);
    assert_eq!(replay.run.run_id, retried.run_id);
    let active_denial = store.claim_period(manual("cross-period", "2026-W37"))
        .expect_err("cross-period pending owner is real even before queue enqueue");
    assert_eq!(active_denial.diagnostic_code(), "xingshi.manual.in_flight");

    drop(inspect);
    drop(store);
    manager.stop(yichen_runtime::StopReason::UserRequest).expect("stop isolated PostgreSQL");
}
