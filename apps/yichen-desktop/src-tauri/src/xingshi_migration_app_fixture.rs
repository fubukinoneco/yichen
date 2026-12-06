use super::*;
use std::fs;

mod bootstrap { include!("xingshi_migration_app_fixture/bootstrap.rs"); }
use bootstrap::NativeApp;
mod owners { include!("xingshi_migration_app_fixture/owners.rs"); }
use owners::{ingest_actual_page, wait_for_stage};
mod package { include!("xingshi_migration_app_fixture/package.rs"); }
use package::copy_verified_export;
mod authorization { include!("xingshi_migration_app_fixture/authorization.rs"); }
mod admission_ledger { include!("xingshi_migration_app_fixture/admission_ledger.rs"); }

#[test]
#[ignore = "requires synthetic Windows Wry, owned PostgreSQL and strict native object access; no provider calls"]
fn real_native_core_broker_controller_original_memory_and_receipt_recovery() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    default_budget().validate().unwrap();
    bootstrap::preflight_query_payload();
    let python = std::env::var_os("YICHEN_TEST_PYTHON").map(PathBuf::from)
        .expect("fixture must not discover a production Python installation");
    let preflight = std::process::Command::new(&python)
        .arg(workspace.join("tests/fixtures/xingshi_migration_app_worker.py"))
        .arg("--fixture-preflight").output().unwrap();
    assert!(preflight.status.success(), "pure original capability payload preflight: {}", String::from_utf8_lossy(&preflight.stderr));
    let approved = workspace.join(".validation/xingshi-migration-app-20261007");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("app-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("synthetic I3 AppHandle fixture retained: {}", root.display());
    let postgres_runtime = std::env::var_os("YICHEN_POSTGRES_RUNTIME").map(PathBuf::from).expect("process-only isolated PG runtime required");
    assert_eq!(postgres_runtime.canonicalize().unwrap(), workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap());
    let runtime = root.join("sidecar-runtime");
    fs::create_dir_all(runtime.join("_internal/core/beichen_hub")).unwrap();
    let launcher = workspace.join("tests/fixtures/xingshi_migration_app_launcher.rs");
    let output = std::process::Command::new("rustc").arg("--edition=2021").arg(&launcher)
        .arg("-o").arg(runtime.join("beichen-sidecar.exe")).output().unwrap();
    assert!(output.status.success(), "isolated fixture launcher: {}", String::from_utf8_lossy(&output.stderr));
    let mut host = NativeApp::new(&root.join("native-data"), &postgres_runtime, runtime);
    admission_ledger::prove_native_import_artifact_boundary(&host, &root);
    let initial = host.probe("read");
    assert_eq!(initial["source_high_watermark"], 2);
    assert_eq!(initial["target_high_watermark"], 1);
    assert_eq!(initial["provider_calls"], 0);
    ingest_actual_page(&host, &initial["target_page"]);
    let initial_visible = host.query();
    assert!(initial_visible.to_string().contains("old target memory, synthetic"));
    assert_eq!(initial_visible["total"], 1);

    let (mut inspect, _) = host.app.state::<DesktopPostgresState>().connect_xingshi_migration_clients_for_scope(&host.scope).unwrap();
    inspect.batch_execute("CREATE TABLE yichen_xingshi.fixture_custom_memory(workspace_id TEXT NOT NULL, body TEXT NOT NULL)").unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.fixture_custom_memory VALUES($1,$2),($3,$4)", &[
        &host.scope.profile.workspace_database_key(), &"correct database-scoped synthetic row",
        &"other-synthetic-workspace", &"other workspace synthetic row",
    ]).unwrap();
    let state = host.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>();
    let accepted_export = state.runtime.register_export(host.app.handle(), "i3-fixture-export-click").unwrap();
    let export_id = accepted_export["operation_id"].as_str().unwrap().to_owned();
    assert_eq!(accepted_export["completed"], false);
    let export = wait_for_stage(&host, &export_id, "exported");
    assert_eq!(export["completed"], true);
    let exported_probe = host.probe("read");
    assert_eq!(state.runtime.definition_set_observations.snapshot(), (12,12), "six tools, two freezes each, one original operation read per freeze");
    assert_eq!(exported_probe["qualification"]["batch_qualification_calls"], 12);
    assert_eq!(exported_probe["qualification"]["scalar_qualification_calls"], 6, "explicit Foundation descriptions retain their scalar check");
    assert_eq!(exported_probe["qualification"]["definition_checks"], 102);
    println!("I3 fixture stage=export_qualification_snapshot native_requests=12 native_operation_reads=12 observations={} utc_ms={}",
        exported_probe["qualification"], ipc::unix_time_ms().unwrap());
    assert_eq!(exported_probe["processed"][&export_id]["result"]["custom_scoped_row_verified"], true);
    let selected = copy_verified_export(&host, &export_id, &root);
    let accepted_import = state.runtime.register_with_selection(host.app.handle(), "i3-fixture-import-click", "import", || Ok(selected)).unwrap();
    let import_id = accepted_import["operation_id"].as_str().unwrap().to_owned();
    assert_eq!(accepted_import["completed"], false);
    let waiting = wait_for_stage(&host, &import_id, "awaiting_confirmation");
    assert_eq!(state.runtime.definition_set_observations.snapshot(), (18,18));
    println!("I3 fixture stage=import_qualification_snapshot native_requests=18 native_operation_reads=18 observations={} utc_ms={}",
        host.probe("read")["qualification"], ipc::unix_time_ms().unwrap());
    let candidate:MigrationMemoryCandidate = serde_json::from_value(waiting["candidate"].clone()).unwrap();
    let sha = candidate.sha256().unwrap();
    assert_eq!(waiting["candidate_sha256"], sha);
    assert_eq!(candidate.workspace_id, host.scope.native.personal_workspace_id);
    assert_eq!(candidate.database_workspace_id.as_deref(), Some(host.scope.profile.workspace_database_key()));
    assert_eq!(waiting["source_count"], 2);
    assert!(!host.query().to_string().contains("synthetic imported history"));
    assert_eq!(host.probe("read")["target_high_watermark"], 1);
    authorization::prove_candidate_rejections(&host, &import_id, &candidate);

    inspect.batch_execute("CREATE FUNCTION yichen_xingshi.fixture_i3_pg_pending() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'synthetic original projection unavailable'; END; $$;
        CREATE TRIGGER fixture_i3_pg_pending BEFORE INSERT ON yichen_xingshi.formal_memory_records
        FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.fixture_i3_pg_pending();").unwrap();
    assert!(state.runtime.confirm_import(host.app.handle(), &import_id, &sha, host.password.clone()).is_err());
    let pending = state.runtime.status_for_local_ui(host.app.handle(), &import_id).unwrap();
    assert_eq!(pending["phase"], "pending_continuation");
    assert_eq!(pending["completed"], false);
    let committed = host.probe("read");
    assert_eq!(committed["target_high_watermark"], 4, "two real source appends and one real native completion");
    let actual_items = committed["target_page"]["items"].as_array().unwrap();
    assert!(actual_items[3].to_string().contains("Stargraph migration completed"));
    let pending_visible = host.query();
    assert!(pending_visible.to_string().contains("old target memory, synthetic"));
    assert!(!pending_visible.to_string().contains("Stargraph migration completed"));
    assert_eq!(pending_visible["total"], 1, "hidden imported and completion rows are not countable before activation");
    let source_after = host.probe("source_append");
    assert_eq!(source_after["source_high_watermark"], 3);
    assert_eq!(source_after["source_running"], true);
    assert_eq!(&source_after["source_page"]["items"].as_array().unwrap()[..2], initial["source_page"]["items"].as_array().unwrap().as_slice(),
        "source IDs, real hashes, receipts and historical bytes remain unchanged");
    let target_after = host.probe("target_append");
    assert_eq!(target_after["target_high_watermark"], 5, "normal target M01 append continues after the committed cutover");
    let original_run = committed["accepted"][&import_id]["run_id"].clone();
    let accepted_count = committed["accepted"].as_object().unwrap().len();
    state.runtime.contexts.lock().unwrap().clear();
    *state.runtime.registry.lock().unwrap() = MigrationOperationRegistry::default();
    host.probe("forget_preparation");
    inspect.batch_execute("DROP TRIGGER fixture_i3_pg_pending ON yichen_xingshi.formal_memory_records;
        DROP FUNCTION yichen_xingshi.fixture_i3_pg_pending();").unwrap();
    let resumed = state.runtime.confirm_import(host.app.handle(), &import_id, &sha, String::new()).unwrap();
    assert_eq!(resumed["completed"], true);
    assert_eq!(resumed["receipt"]["completion_origin_m01_seq"], 4);
    assert_eq!(resumed["receipt"]["source_count"], 2);
    assert_eq!(resumed["receipt"]["workspace_id"], host.scope.profile.workspace_database_key());
    let replayed = state.runtime.confirm_import(host.app.handle(), &import_id, &sha, String::new()).unwrap();
    assert_eq!(replayed["receipt"], resumed["receipt"]);
    let final_probe = host.probe("read");
    assert_eq!(final_probe["accepted"].as_object().unwrap().len(), accepted_count, "lookup recovery never rebuilds an accepted run");
    assert_eq!(final_probe["accepted"][&import_id]["run_id"], original_run);
    assert_eq!(final_probe["target_high_watermark"], 5, "one completion, no retry append or renumbering");
    assert_eq!(final_probe["target_page"]["items"][0], initial["target_page"]["items"][0], "old target technical entry is not rewritten or erased");
    assert_eq!(final_probe["provider_calls"], 0);
    let page = host.query();
    let visible = page.to_string();
    assert!(visible.contains("synthetic imported history") && visible.contains("Stargraph migration completed")
        && visible.contains("ordinary target memory after cutover"), "actual original native query: {visible}");
    assert!(!visible.contains("old target memory, synthetic"));
    assert_eq!(page["total"], 4, "two imported rows, one completion and one ordinary post-cutover row; old history is excluded from count");
    assert_eq!(page["records"].as_array().unwrap().len(), 4, "this small fixture fits a single complete page");
    let generations:Vec<(i64,i64)> = inspect.query("SELECT origin_m01_seq,history_generation FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 ORDER BY origin_m01_seq",
        &[&host.scope.profile.workspace_database_key()]).unwrap().into_iter().map(|row| (row.get(0),row.get(1))).collect();
    assert_eq!(generations, vec![(1,0),(2,1),(3,1),(4,1),(5,1)]);
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1", &[&host.scope.native.personal_workspace_id]).unwrap().get::<_,i64>(0), 0,
        "personal target ID is not the database query selector");
    assert_eq!(state.runtime.status_for_local_ui(host.app.handle(), &import_id).unwrap()["completed"], true);
    drop(state);
    drop(inspect);
    host.finish();
}
