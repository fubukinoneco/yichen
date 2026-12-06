#![cfg(windows)]
use std::{fs, io::Write, path::PathBuf, time::Instant};
use serde_json::json;
use yichen_contracts::PlanningTaskTreeGetRequest;
use yichen_planning::{planning_migration_set, PlanningScope, PostgresPlanningService};
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, MigrationSet,
    PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;

#[path = "support/planning_shape_seed.rs"]
mod planning_shape_seed;
use planning_shape_seed::SHAPE_V6_SEED_SQL;

const SHAPE_V7_SQL: &str = include_str!("../src/migrations/0007_task_projection.sql");

fn shape_v7_cancellation_reason(sqlstate: Option<&str>, message: Option<&str>) -> Option<&'static str> {
    if sqlstate != Some("57014") { return None; }
    Some(match message {
        Some("canceling statement due to statement timeout") => "statement_timeout",
        Some("canceling statement due to user request") => "user_request",
        _ => "unknown",
    })
}

fn shape_v7_db_failure(phase: &'static str, error: &postgres::Error) -> serde_json::Value {
    let database = error.as_db_error();
    let sqlstate = database.map(|error| error.code().code()).filter(|code|
        code.len() == 5 && code.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()));
    // Internal position includes SQL text in the driver type; deliberately keep
    // only its numeric offset, never message/detail/hint/context/query or source.
    let position = database.and_then(|error| error.position()).map(|position| match position {
        postgres::error::ErrorPosition::Original(offset) => json!({"kind":"original","offset":offset}),
        postgres::error::ErrorPosition::Internal { position, .. } => json!({"kind":"internal","offset":position}),
    });
    json!({"phase":phase,"kind":if database.is_some() {"postgres_sql_error"} else {"postgres_client_error"},
        "sqlstate":sqlstate,"position":position,
        "cancellation":shape_v7_cancellation_reason(sqlstate, database.map(|error| error.message()))})
}

fn shape_v7_runtime_failure(phase: &'static str, error: &yichen_postgres_runtime::PostgresRuntimeError) -> serde_json::Value {
    json!({"phase":phase,"kind":"postgres_runtime_error","runtime_kind":format!("{:?}", error.kind())})
}

fn shape_v7_hold(phase: &'static str, reason: &'static str) -> serde_json::Value {
    json!({"phase":phase,"kind":"hold","reason":reason})
}

#[derive(serde::Serialize, PartialEq, Eq)]
struct ShapeV7Preflight {
    versions: Vec<i32>,
    original_v6_checksums_match: bool,
    v7_registered: bool,
    v7_objects_absent: bool,
    no_other_workspace_clients: bool,
}
impl ShapeV7Preflight {
    fn admitted(&self) -> bool {
        self.original_v6_checksums_match && !self.v7_registered && self.v7_objects_absent
            && self.no_other_workspace_clients
    }
}

fn shape_v7_preflight(client: &mut impl postgres::GenericClient, migrations: &MigrationSet,
    phase: &'static str) -> Result<ShapeV7Preflight, serde_json::Value> {
    let registry = client.query_one("SELECT to_regclass('yichen_runtime.schema_migrations') IS NOT NULL", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    if !registry.try_get::<_, bool>(0).map_err(|error| shape_v7_db_failure(phase, &error))? {
        return Err(shape_v7_hold(phase, "original_registry_missing"));
    }
    let rows = client.query("SELECT version,checksum::text FROM yichen_runtime.schema_migrations WHERE module_name=$1 ORDER BY version",
        &[&migrations.module().as_str()]).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let history: Vec<(i32, String)> = rows.iter().map(|row| Ok((
        row.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?,
        row.try_get(1).map_err(|error| shape_v7_db_failure(phase, &error))?,
    ))).collect::<Result<_, serde_json::Value>>()?;
    let facts = client.query_one("SELECT
        to_regclass('yichen_planning.task_projection') IS NULL
            AND to_regclass('yichen_planning.task_projection_guard') IS NULL
            AND to_regclass('yichen_planning.planning_items_parent_sort') IS NULL
            AND to_regprocedure('yichen_planning.guard_task_projection()') IS NULL
            AND NOT EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid=to_regclass('yichen_planning.items')
                AND tgname='planning_task_projection_guard' AND NOT tgisinternal),
        NOT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database()
            AND pid<>pg_backend_pid() AND backend_type='client backend')", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    let versions: Vec<_> = history.iter().map(|(version, _)| *version).collect();
    Ok(ShapeV7Preflight {
        original_v6_checksums_match: history.len() == 6 && history.iter().zip(migrations.migrations()).all(|((version, checksum), expected)|
            u32::try_from(*version).ok() == Some(expected.version()) && checksum == expected.checksum()),
        v7_registered: versions.contains(&7), versions,
        v7_objects_absent: facts.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?,
        no_other_workspace_clients: facts.try_get(1).map_err(|error| shape_v7_db_failure(phase, &error))?,
    })
}

fn shape_v7_timeouts(client: &mut impl postgres::GenericClient, phase: &'static str)
    -> Result<Vec<String>, serde_json::Value> {
    let row = client.query_one("SELECT current_setting('statement_timeout'),current_setting('lock_timeout'),current_setting('idle_in_transaction_session_timeout')", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    (0usize..3).map(|slot| row.try_get(slot).map_err(|error| shape_v7_db_failure(phase, &error))).collect()
}

fn shape_v7_original_batch(manager: &PostgresProcessManager, migrations: &MigrationSet,
    report: &mut serde_json::Value) -> Result<(), serde_json::Value> {
    let catalog = manager.database_catalog().map_err(|error| shape_v7_runtime_failure("catalog", &error))?;
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).map_err(|error| shape_v7_runtime_failure("workspace_key", &error))?;
    let target = DatabaseTarget::workspace(&key);
    // No ensure_database, initializer, registry bootstrap, migration receipt or
    // business-content query belongs to this diagnostic of the retained fixture.
    let mut client = catalog.connect(&target).map_err(|error| shape_v7_runtime_failure("connect", &error))?;
    let result = (|| {
        let ordinary = shape_v7_timeouts(&mut client, "ordinary_timeouts")?;
        report["ordinary_timeouts"] = json!(ordinary);
        if ordinary != ["5s", "2s", "10s"] { return Err(shape_v7_hold("ordinary_timeouts", "original_connection_timeouts_changed")); }
        let before = shape_v7_preflight(&mut client, migrations, "before")?;
        report["before"] = json!(&before);
        if !before.admitted() { return Err(shape_v7_hold("before", "original_v6_uncommitted_v7_state_required")); }
        let mut tx = client.transaction().map_err(|error| shape_v7_db_failure("transaction", &error))?;
        let attempt = (|| {
            tx.batch_execute("SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='0'; SET LOCAL idle_in_transaction_session_timeout='30s'")
                .map_err(|error| shape_v7_db_failure("apply_configuration", &error))?;
            let locked: bool = tx.query_one("SELECT pg_try_advisory_xact_lock($1)", &[&90_421_017i64])
                .map_err(|error| shape_v7_db_failure("migration_lock", &error))?.try_get(0)
                .map_err(|error| shape_v7_db_failure("migration_lock", &error))?;
            if !locked { return Err(shape_v7_hold("migration_lock", "original_migration_lock_busy")); }
            let locked_state = shape_v7_preflight(&mut tx, migrations, "locked_before")?;
            report["locked_before"] = json!(&locked_state);
            if locked_state != before { return Err(shape_v7_hold("locked_before", "preflight_changed_before_original_batch")); }
            let apply = shape_v7_timeouts(&mut tx, "apply_timeouts")?;
            report["apply_timeouts"] = json!(apply);
            if apply != ["30s", "0", "30s"] { return Err(shape_v7_hold("apply_timeouts", "original_apply_timeouts_not_installed")); }
            let started = Instant::now();
            // The original include_str bytes are sent once as a whole batch.
            // Never split SQL at semicolons, skip a statement or commit/register v7.
            let batch = tx.batch_execute(SHAPE_V7_SQL);
            report["original_batch_elapsed_ms"] = json!(started.elapsed().as_millis());
            report["original_batch_observed"] = json!(true);
            match batch {
                Ok(()) => { report["original_batch"] = json!({"outcome":"succeeded_before_rollback"}); Ok(()) },
                Err(error) => {
                    let safe = shape_v7_db_failure("original_batch", &error);
                    report["original_batch"] = json!({"outcome":"failed_before_rollback","error":safe});
                    if error.as_db_error().is_some() { Ok(()) } else { Err(safe) }
                },
            }
        })();
        // Explicit rollback is required after success, SQL refusal, or an early
        // transactional guard failure. There is intentionally no commit path.
        let rollback = tx.rollback().map_err(|error| shape_v7_db_failure("rollback", &error));
        report["rollback"] = match &rollback { Ok(()) => json!({"ok":true}), Err(error) => json!({"ok":false,"error":error}) };
        rollback?;
        let after = shape_v7_preflight(&mut client, migrations, "after_rollback")?;
        report["after_rollback"] = json!(&after);
        let restored = shape_v7_timeouts(&mut client, "restored_timeouts")?;
        report["restored_timeouts"] = json!(restored);
        report["retained_state_unchanged"] = json!(after == before && after.admitted() && restored == ordinary);
        if after != before || !after.admitted() || restored != ordinary {
            return Err(shape_v7_hold("after_rollback", "original_schema_or_timeouts_not_restored"));
        }
        attempt?;
        Ok(())
    })();
    drop(client);
    result
}

fn shape_v7_write_report(path: &std::path::Path, report: &serde_json::Value) {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path)
        .expect("fresh bounded diagnostic receipt only; no overwrite");
    serde_json::to_writer_pretty(&mut file, report).expect("fixed diagnostic fields serialize");
    file.flush().expect("flush owned diagnostic receipt");
    file.sync_all().expect("sync owned diagnostic receipt");
}

#[test]
#[ignore = "explicit restart of only the retained synthetic shape-a01 cluster; original v7 SQL once with rollback and safe diagnostics, no migration acceptance"]
fn diagnose_retained_shape_v7_original_batch_with_rollback_only() {
    use std::os::windows::fs::MetadataExt;
    use sha2::{Digest, Sha256};
    use yichen_postgres_runtime::{ClusterState, PostgresStartOutcome, PostgresStopOutcome};
    assert!(!cfg!(debug_assertions), "original normal release planning harness only");
    assert_eq!(std::env::var("YICHEN_PLANNING_SHAPE_DIAGNOSTIC_APPROVED").ok().as_deref(), Some("retained-a01-rollback-only"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let validation = workspace.join(".validation/r10-20261016").canonicalize().unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_ROOT").expect("exact retained synthetic root")).canonicalize().unwrap();
    assert_eq!(root, validation.join("planning-shape-owned-a01"));
    let receipt = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_DIAGNOSTIC_RECEIPT_ROOT").expect("fresh diagnostic supervisor receipt")).canonicalize().unwrap();
    assert_eq!(receipt.parent(), Some(validation.as_path()));
    assert!(receipt.file_name().unwrap().to_str().unwrap().starts_with("planning-shape-v7-diagnostic-"));
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("original admitted runtime")).canonicalize().unwrap();
    assert_eq!(runtime, workspace.join("build/yichen-r9-20261015-a04-native-assets/runtime/postgresql").canonicalize().unwrap());
    let cluster = root.join("cluster");
    for path in [&root, &receipt, &cluster] {
        for ancestor in path.ancestors() {
            assert_eq!(fs::symlink_metadata(ancestor).unwrap().file_attributes() & 0x400, 0, "no reparse fixture or receipt route");
        }
    }
    assert!(!cluster.join("postmaster.pid").exists(), "HOLD: never adopt a running or unknown prior postmaster");
    assert_eq!(PostgresClusterInitializer::new(&runtime, &cluster).unwrap().inspect(), ClusterState::Ready);
    let migrations = planning_migration_set().unwrap();
    assert_eq!(migrations.migrations().len(), 7);
    assert_eq!(migrations.migrations()[6].version(), 7);
    let checksum = format!("{:x}", Sha256::digest(SHAPE_V7_SQL.as_bytes()));
    assert_eq!(checksum, migrations.migrations()[6].checksum(), "only the original immutable v7 SQL bytes");
    shape_v7_write_report(&root.join("v7-original-batch-diagnostic-claimed.json"), &json!({"schema_version":1,
        "original_test_pid":std::process::id(),"receipt_root":receipt,"retained_root":root,
        "migration_sha256":checksum,"one_batch_only":true,"rollback_only":true}));
    println!("planning_shape_v7_diagnostic_claimed pid={} receipt={}", std::process::id(), receipt.display());
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    let mut report = json!({"schema_version":1,"synthetic_only":true,"retained_root":root,
        "migration_version":7,"migration_sha256":checksum,"migration_bytes":SHAPE_V7_SQL.len(),
        "registry_writes":false,"commit_attempted":false,"original_batch_observed":false,
        "diagnostic_capture_complete":false,"migration_acceptance_passed":false,"cleanup_performed":false});
    let start = manager.start();
    let started = matches!(&start, Ok(PostgresStartOutcome::Started { .. }));
    report["owned_postmaster_pid"] = json!(manager.snapshot().operating_system_pid);
    match &start {
        Ok(PostgresStartOutcome::Started { .. }) => report["start"] = json!({"outcome":"started_original_cluster"}),
        Ok(PostgresStartOutcome::AlreadyRunning { .. }) => {
            report["start"] = shape_v7_hold("start", "unexpected_running_postmaster_preserved");
            shape_v7_write_report(&receipt.join("diagnostic.json"), &report);
            // start() adopted a raced existing process, not this attempt's child.
            // Preserve it instead of allowing Drop to stop an unowned instance.
            std::mem::forget(manager);
            panic!("HOLD: unexpected running retained postmaster; no SQL or stop performed");
        },
        Err(error) => report["start"] = shape_v7_runtime_failure("start", error),
    }
    let diagnostic = if started { shape_v7_original_batch(&manager, &migrations, &mut report) }
        else { Err(shape_v7_hold("start", "original_cluster_not_started")) };
    if let Err(error) = &diagnostic { report["diagnostic_failure"] = error.clone(); }
    // The client has been explicitly dropped before the ordinary manager stop.
    // The wrapper supplies no extra kill, retry, initializer or cleanup fallback.
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    report["formal_stop"] = match &stopped {
        Ok(PostgresStopOutcome::Stopped) => json!({"outcome":"stopped"}),
        Ok(PostgresStopOutcome::AlreadyStopped) => json!({"outcome":"already_stopped"}),
        Err(error) => shape_v7_runtime_failure("formal_stop", error),
    };
    let complete = started && diagnostic.is_ok() && matches!(stopped, Ok(PostgresStopOutcome::Stopped))
        && !cluster.join("postmaster.pid").exists();
    report["postmaster_pid_file_absent"] = json!(!cluster.join("postmaster.pid").exists());
    report["diagnostic_capture_complete"] = json!(complete);
    shape_v7_write_report(&receipt.join("diagnostic.json"), &report);
    assert!(complete, "HOLD: retained diagnostic incomplete; inspect fixed-field receipt, never rerun or alter v7 automatically");
}

#[test]
#[ignore = "new isolated synthetic PostgreSQL; one deep5000/star5000 comparison"]
fn full_tree_reads_compare_equal_size_deep_and_star_under_original_timeout() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let expected = workspace.join(".validation/r10-20261016/planning-shape-owned-a01");
    let root = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_ROOT").expect("fixed evidence root"));
    assert_eq!(root.file_name(), expected.file_name());
    assert_eq!(root.parent().unwrap().canonicalize().unwrap(), workspace.join(".validation/r10-20261016"));
    let root = expected;
    fs::create_dir(&root).expect("fresh retained fixture; no retry/overwrite");
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("approved runtime"));
    assert_eq!(runtime.canonicalize().unwrap(), workspace.join("build/yichen-r9-20261015-a04-native-assets/runtime/postgresql").canonicalize().unwrap());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().expect("isolated original runtime start");
    let mut observations = vec![];
    let mut passed = true;
    {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("d".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let migrations = planning_migration_set().unwrap();
        let v6 = MigrationSet::new(migrations.module().clone(), migrations.migrations()[..6].to_vec()).unwrap();
        catalog.apply_migrations(&target, &v6).unwrap();
        let mut seed = catalog.connect(&target).unwrap();
        seed.batch_execute(SHAPE_V6_SEED_SQL).unwrap();
        let migration_started = Instant::now();
        catalog.apply_migrations(&target, &migrations).expect("standard real v7 projection migration, no forged rollup");
        observations.push(json!({"phase":"standard_migration","milliseconds":migration_started.elapsed().as_millis()}));
        let timeout: String = seed.query_one("SHOW statement_timeout", &[]).unwrap().get(0);
        assert_eq!(timeout, "5s", "never increase the original database timeout");
        drop(seed);
        let service = PostgresPlanningService::new(catalog.connect(&target).unwrap());
        for shape in ["star", "deep"] {
            let scope = PlanningScope::new(format!("shape-{shape}")).unwrap();
            let started = Instant::now();
            let result = service.task_tree_get(&scope, PlanningTaskTreeGetRequest {task_id: format!("{shape}-5000")});
            let milliseconds = started.elapsed().as_millis();
            match result {
                Ok(tree) => {
                    let ids: std::collections::BTreeSet<_> = tree.items.iter().map(|item| &item.item_id).collect();
                    let valid = tree.items.len() == 5000 && ids.len() == 5000
                        && tree.root_task_id == format!("{shape}-1") && milliseconds < 5000;
                    passed &= valid;
                    observations.push(json!({"phase":"full_tree","shape":shape,"milliseconds":milliseconds,
                        "items":tree.items.len(),"unique_ids":ids.len(),"root":tree.root_task_id,
                        "within_original_five_seconds":milliseconds<5000,"passed":valid}));
                    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(root.join(format!("{shape}-tree.json"))).unwrap();
                    serde_json::to_writer(&mut file, &tree).unwrap();
                    file.flush().unwrap();
                },
                Err(error) => {
                    passed = false;
                    observations.push(json!({"phase":"full_tree","shape":shape,"milliseconds":milliseconds,
                        "error_kind":format!("{:?}", error.kind()),"passed":false}));
                },
            }
        }
    }
    manager.stop(StopReason::ApplicationShutdown).expect("formal isolated stop, no kill fallback");
    let report = json!({"schema_version":1,"synthetic_only":true,"statement_timeout":"5s",
        "observations":observations,"passed":passed,"cluster_retained":true,
        "normal_app_or_old_planning_data_touched":false});
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(root.join("results.json")).unwrap();
    serde_json::to_writer_pretty(&mut file, &report).unwrap();
    file.flush().unwrap();
    eprintln!("planning_shape_evidence={}", root.display());
    assert!(passed, "retain actual shape failure; do not increase timeout or call it a normal GUI pass");
}

const SHAPE_V7_ORIGINAL_SHA256: &str = "46ea3cb5e91d2e22f997f407e23628e71dabd00c4530b851d618bac7f14c09bd";
const SHAPE_V7_STAGE_MARKERS: [(&str, &str, bool); 9] = [
    ("forest_validation", "", false),
    ("parent_sort_index", "CREATE INDEX planning_items_parent_sort ON ", false),
    ("projection_table", "CREATE TABLE yichen_planning.task_projection (", false),
    ("projection_insert", "WITH RECURSIVE nodes AS (", true),
    ("completion_insert", "-- Existing v6 clocks and operation receipts", true),
    ("guard_table", "CREATE TABLE yichen_planning.task_projection_guard (", false),
    ("guard_seed", "INSERT INTO yichen_planning.task_projection_guard SELECT DISTINCT", true),
    ("guard_function", "-- This is an invalidation fence", false),
    ("guard_trigger", "CREATE TRIGGER planning_task_projection_guard BEFORE", false),
];

struct ShapeV7Stage<'a> {
    index: usize,
    label: &'static str,
    start: usize,
    end: usize,
    explain: bool,
    sql: &'a str,
}

fn shape_v7_stages(source: &str) -> Result<Vec<ShapeV7Stage<'_>>, serde_json::Value> {
    let mut offsets = vec![0];
    for (_, marker, _) in SHAPE_V7_STAGE_MARKERS.iter().skip(1) {
        let mut found = source.match_indices(*marker);
        let Some((offset, _)) = found.next() else { return Err(shape_v7_hold("stage_source", "missing_original_marker")); };
        if found.next().is_some() { return Err(shape_v7_hold("stage_source", "duplicate_original_marker")); }
        if offset <= *offsets.last().unwrap() { return Err(shape_v7_hold("stage_source", "original_markers_out_of_order")); }
        offsets.push(offset);
    }
    offsets.push(source.len());
    let mut stages = Vec::with_capacity(9);
    for (index, (label, _, explain)) in SHAPE_V7_STAGE_MARKERS.iter().enumerate() {
        let (start, end) = (offsets[index], offsets[index + 1]);
        if start >= end || !source.is_char_boundary(start) || !source.is_char_boundary(end) {
            return Err(shape_v7_hold("stage_source", "empty_or_invalid_original_slice"));
        }
        stages.push(ShapeV7Stage { index: index + 1, label: *label, start, end, explain: *explain, sql: &source[start..end] });
    }
    if stages.iter().map(|stage| stage.sql).collect::<String>().as_bytes() != source.as_bytes() {
        return Err(shape_v7_hold("stage_source", "original_bytes_not_lossless"));
    }
    Ok(stages)
}

#[derive(serde::Serialize)]
struct ShapeV7PlanNode {
    ordinal: usize,
    parent_ordinal: Option<usize>,
    child_ordinal: usize,
    depth: usize,
    node_type: &'static str,
    join_type: Option<&'static str>,
    parent_relationship: Option<&'static str>,
    cte: Option<&'static str>,
    startup_cost: Option<f64>,
    total_cost: Option<f64>,
    estimated_rows: Option<f64>,
    estimated_width: Option<f64>,
    parallel_aware: Option<bool>,
    async_capable: Option<bool>,
}

#[derive(serde::Serialize)]
struct ShapeV7Plan {
    nodes: Vec<ShapeV7PlanNode>,
    truncated: bool,
    unknown_mapping: bool,
}

fn shape_v7_plan_tag(value: &serde_json::Value, key: &'static str, allowed: &[&'static str],
    required: bool, unknown: &mut bool) -> Result<Option<&'static str>, serde_json::Value> {
    let Some(raw) = value.get(key) else {
        return if required { Err(shape_v7_hold("plan_sanitize", "required_node_tag_missing")) } else { Ok(None) };
    };
    let Some(raw) = raw.as_str() else { return Err(shape_v7_hold("plan_sanitize", "node_tag_not_string")); };
    let mapped = allowed.iter().copied().find(|known| *known == raw).unwrap_or_else(|| { *unknown = true; "other" });
    Ok(Some(mapped))
}

fn shape_v7_plan_number(value: &serde_json::Value, key: &'static str) -> Result<Option<f64>, serde_json::Value> {
    let Some(value) = value.get(key) else { return Ok(None); };
    value.as_f64().filter(|value| value.is_finite()).map(Some)
        .ok_or_else(|| shape_v7_hold("plan_sanitize", "estimate_not_finite_number"))
}

fn shape_v7_plan_bool(value: &serde_json::Value, key: &'static str) -> Result<Option<bool>, serde_json::Value> {
    let Some(value) = value.get(key) else { return Ok(None); };
    value.as_bool().map(Some).ok_or_else(|| shape_v7_hold("plan_sanitize", "plan_flag_not_boolean"))
}

fn shape_v7_sanitize_plan(raw: &serde_json::Value) -> Result<ShapeV7Plan, serde_json::Value> {
    const NODES: &[&str] = &["Result", "ProjectSet", "ModifyTable", "Append", "Merge Append", "Recursive Union",
        "BitmapAnd", "BitmapOr", "Nested Loop", "Merge Join", "Hash Join", "Seq Scan", "Gather", "Gather Merge",
        "Index Scan", "Index Only Scan", "Bitmap Index Scan", "Bitmap Heap Scan", "Tid Scan", "Tid Range Scan",
        "Subquery Scan", "Function Scan", "Table Function Scan", "Values Scan", "CTE Scan", "Named Tuplestore Scan",
        "WorkTable Scan", "Foreign Scan", "Custom Scan", "Materialize", "Memoize", "Sort", "Incremental Sort",
        "Group", "Aggregate", "WindowAgg", "Unique", "SetOp", "LockRows", "Limit", "Hash"];
    const NODE_LIMIT: usize = 512;
    const DEPTH_LIMIT: usize = 32;
    const BYTE_LIMIT: usize = 64 * 1024;
    let Some(roots) = raw.as_array().filter(|values| values.len() == 1) else {
        return Err(shape_v7_hold("plan_sanitize", "one_plan_root_required"));
    };
    let Some(root) = roots[0].get("Plan").filter(|value| value.is_object()) else {
        return Err(shape_v7_hold("plan_sanitize", "plan_object_missing"));
    };
    let mut output = ShapeV7Plan { nodes: Vec::new(), truncated: false, unknown_mapping: false };
    let mut stack = vec![(None, 0, 0, root)];
    let mut bytes = 256usize;
    while let Some((parent, child, depth, raw)) = stack.pop() {
        if depth > DEPTH_LIMIT || output.nodes.len() == NODE_LIMIT { output.truncated = true; break; }
        if !raw.is_object() { return Err(shape_v7_hold("plan_sanitize", "child_plan_not_object")); }
        let node = ShapeV7PlanNode { ordinal: output.nodes.len(), parent_ordinal: parent, child_ordinal: child, depth,
            node_type: shape_v7_plan_tag(raw, "Node Type", NODES, true, &mut output.unknown_mapping)?.unwrap(),
            join_type: shape_v7_plan_tag(raw, "Join Type", &["Inner", "Left", "Full", "Right", "Semi", "Anti", "Right Anti"], false, &mut output.unknown_mapping)?,
            parent_relationship: shape_v7_plan_tag(raw, "Parent Relationship", &["Outer", "Inner", "SubPlan", "InitPlan", "Member"], false, &mut output.unknown_mapping)?,
            cte: shape_v7_plan_tag(raw, "CTE Name", &["nodes", "forest", "contributions", "totals", "children"], false, &mut output.unknown_mapping)?,
            startup_cost: shape_v7_plan_number(raw, "Startup Cost")?, total_cost: shape_v7_plan_number(raw, "Total Cost")?,
            estimated_rows: shape_v7_plan_number(raw, "Plan Rows")?, estimated_width: shape_v7_plan_number(raw, "Plan Width")?,
            parallel_aware: shape_v7_plan_bool(raw, "Parallel Aware")?, async_capable: shape_v7_plan_bool(raw, "Async Capable")? };
        let encoded = serde_json::to_vec(&node).map_err(|_| shape_v7_hold("plan_sanitize", "sanitized_node_encoding_failed"))?;
        if bytes.saturating_add(encoded.len() + 1) > BYTE_LIMIT { output.truncated = true; break; }
        bytes += encoded.len() + 1;
        let ordinal = node.ordinal;
        output.nodes.push(node);
        if let Some(children) = raw.get("Plans") {
            let Some(children) = children.as_array() else { return Err(shape_v7_hold("plan_sanitize", "child_plans_not_array")); };
            if depth == DEPTH_LIMIT && !children.is_empty() { output.truncated = true; continue; }
            let available = NODE_LIMIT.saturating_sub(output.nodes.len() + stack.len());
            if children.len() > available { output.truncated = true; }
            for (index, next) in children.iter().take(available).enumerate().rev() {
                stack.push((Some(ordinal), index, depth + 1, next));
            }
        }
    }
    if serde_json::to_vec(&output).map_err(|_| shape_v7_hold("plan_sanitize", "sanitized_plan_encoding_failed"))?.len() > BYTE_LIMIT {
        return Err(shape_v7_hold("plan_sanitize", "sanitized_plan_byte_limit"));
    }
    Ok(output)
}

struct ShapeV7StageFailure {
    phase: &'static str,
    safe: serde_json::Value,
    captured_sql_error: bool,
}

fn shape_v7_explain(tx: &mut postgres::Transaction<'_>, stage: &ShapeV7Stage<'_>) -> Result<ShapeV7Plan, ShapeV7StageFailure> {
    let sql = format!("EXPLAIN (ANALYZE FALSE, VERBOSE FALSE, COSTS TRUE, FORMAT JSON)\n{}", stage.sql);
    let rows = tx.query(&sql, &[]).map_err(|error| ShapeV7StageFailure { phase: "explain",
        safe: shape_v7_db_failure("stage_explain", &error), captured_sql_error: error.as_db_error().is_some() })?;
    if rows.len() != 1 { return Err(ShapeV7StageFailure { phase: "plan_decode",
        safe: shape_v7_hold("plan_decode", "one_explain_row_required"), captured_sql_error: false }); }
    let raw: serde_json::Value = rows[0].try_get(0).map_err(|error| ShapeV7StageFailure { phase: "plan_decode",
        safe: shape_v7_db_failure("plan_decode", &error), captured_sql_error: false })?;
    shape_v7_sanitize_plan(&raw).map_err(|safe| ShapeV7StageFailure { phase: "plan_sanitize", safe, captured_sql_error: false })
}

fn shape_v7_statistics(client: &mut postgres::Client, phase: &'static str) -> Result<serde_json::Value, serde_json::Value> {
    let row = client.query_one("SELECT c.reltuples::double precision,c.relpages::bigint,
        s.last_analyze IS NOT NULL,s.last_autoanalyze IS NOT NULL,s.analyze_count,s.autoanalyze_count,
        s.n_live_tup,s.n_mod_since_analyze,
        EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND backend_type='autovacuum worker')
        FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        LEFT JOIN pg_stat_all_tables s ON s.relid=c.oid
        WHERE n.nspname='yichen_planning' AND c.relname='items'", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    let tuples: f64 = row.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?;
    if !tuples.is_finite() { return Err(shape_v7_hold(phase, "relation_estimate_not_finite")); }
    let names = ["scope_id", "kind", "item_id", "parent_task_id"];
    let mut columns: Vec<_> = names.iter().map(|name| json!({"column":name,"present":false})).collect();
    let rows = client.query("SELECT attname,null_frac::double precision,n_distinct::double precision,avg_width::bigint,correlation::double precision
        FROM pg_stats WHERE schemaname='yichen_planning' AND tablename='items' AND NOT inherited
            AND attname IN ('scope_id','kind','item_id','parent_task_id')", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    for row in rows {
        let name: String = row.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?;
        let Some(slot) = names.iter().position(|known| *known == name) else {
            return Err(shape_v7_hold(phase, "unexpected_statistics_column"));
        };
        if columns[slot]["present"] == true { return Err(shape_v7_hold(phase, "duplicate_statistics_column")); }
        let null_frac: Option<f64> = row.try_get(1).map_err(|error| shape_v7_db_failure(phase, &error))?;
        let distinct: Option<f64> = row.try_get(2).map_err(|error| shape_v7_db_failure(phase, &error))?;
        let width: Option<i64> = row.try_get(3).map_err(|error| shape_v7_db_failure(phase, &error))?;
        let correlation: Option<f64> = row.try_get(4).map_err(|error| shape_v7_db_failure(phase, &error))?;
        if [null_frac, distinct, correlation].into_iter().flatten().any(|value| !value.is_finite()) {
            return Err(shape_v7_hold(phase, "column_estimate_not_finite"));
        }
        columns[slot] = json!({"column":names[slot],"present":true,"null_frac":null_frac,
            "n_distinct_estimate":distinct,"avg_width_estimate":width,"correlation":correlation});
    }
    Ok(json!({"observation_only":true,"reltuples_estimate":tuples,
        "relpages":row.try_get::<_, i64>(1).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "has_analyze_timestamp":row.try_get::<_, bool>(2).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "has_autoanalyze_timestamp":row.try_get::<_, bool>(3).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "analyze_count":row.try_get::<_, Option<i64>>(4).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "autoanalyze_count":row.try_get::<_, Option<i64>>(5).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "live_rows_estimate":row.try_get::<_, Option<i64>>(6).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "modifications_since_analyze_estimate":row.try_get::<_, Option<i64>>(7).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "autovacuum_worker_on_database":row.try_get::<_, bool>(8).map_err(|error| shape_v7_db_failure(phase, &error))?,
        "known_columns":columns}))
}

fn shape_v7_mark_budget(records: &mut [serde_json::Value], stages: &[ShapeV7Stage<'_>], from: usize) {
    for (record, stage) in records.iter_mut().zip(stages).skip(from) {
        if record["execute"]["outcome"] == "not_attempted" {
            record["execute"]["outcome"] = json!("diagnostic_budget_exhausted");
        }
        if stage.explain && record["explain"]["outcome"] == "not_attempted" {
            record["explain"]["outcome"] = json!("diagnostic_budget_exhausted");
        }
    }
}

fn shape_v7_stage_records(stages: &[ShapeV7Stage<'_>]) -> Vec<serde_json::Value> {
    stages.iter().map(|stage| json!({"stage":stage.index,"label":stage.label,
        "start_byte":stage.start,"end_byte":stage.end,
        "explain":{"outcome":if stage.explain {"not_attempted"} else {"not_applicable"}},
        "execute":{"outcome":"not_attempted"}})).collect()
}

fn shape_v7_run_stages(tx: &mut postgres::Transaction<'_>, stages: &[ShapeV7Stage<'_>],
    report: &mut serde_json::Value) -> Result<(), serde_json::Value> {
    let mut records = shape_v7_stage_records(stages);
    let started = Instant::now();
    let mut dispatched = 0;
    let mut succeeded = 0;
    let mut explained = 0;
    let mut plan_complete = true;
    let mut budget_exhausted = false;
    let mut first_failure_stage = None;
    let mut first_failure_phase = None;
    let mut fatal = None;
    for (slot, stage) in stages.iter().enumerate() {
        if stage.explain {
            if started.elapsed() >= std::time::Duration::from_secs(45) {
                budget_exhausted = true; shape_v7_mark_budget(&mut records, stages, slot); break;
            }
            let phase_started = Instant::now();
            let result = shape_v7_explain(tx, stage);
            let milliseconds = phase_started.elapsed().as_millis();
            match result {
                Ok(plan) => {
                    explained += 1;
                    plan_complete &= !plan.truncated && !plan.unknown_mapping;
                    records[slot]["explain"] = json!({"outcome":"estimated_only","milliseconds":milliseconds,
                        "analyze":false,"plan_complete":!plan.truncated && !plan.unknown_mapping,"plan":plan});
                },
                Err(failure) => {
                    first_failure_stage = Some(stage.index); first_failure_phase = Some(failure.phase);
                    records[slot]["explain"] = json!({"outcome":"failed","phase":failure.phase,
                        "milliseconds":milliseconds,"error":failure.safe});
                    if !failure.captured_sql_error { fatal = Some(failure.safe); }
                    break;
                },
            }
        }
        if started.elapsed() >= std::time::Duration::from_secs(45) {
            budget_exhausted = true; shape_v7_mark_budget(&mut records, stages, slot); break;
        }
        let phase_started = Instant::now();
        dispatched += 1;
        let result = tx.batch_execute(stage.sql);
        let milliseconds = phase_started.elapsed().as_millis();
        match result {
            Ok(()) => {
                succeeded += 1;
                records[slot]["execute"] = json!({"outcome":"succeeded_before_rollback","milliseconds":milliseconds});
            },
            Err(error) => {
                let safe = shape_v7_db_failure("stage_execute", &error);
                first_failure_stage = Some(stage.index); first_failure_phase = Some("execute");
                records[slot]["execute"] = json!({"outcome":"failed_before_rollback","milliseconds":milliseconds,"error":safe});
                if error.as_db_error().is_none() { fatal = Some(safe); }
                break;
            },
        }
    }
    report["stages"] = json!(records);
    report["staged_sql_elapsed_ms"] = json!(started.elapsed().as_millis());
    report["original_stage_dispatch_count"] = json!(dispatched);
    report["original_stages_succeeded"] = json!(succeeded);
    report["estimated_plans_observed"] = json!(explained);
    report["first_failure_stage"] = json!(first_failure_stage);
    report["first_failure_phase"] = json!(first_failure_phase);
    report["all_stages_executed"] = json!(dispatched == 9);
    report["all_stages_succeeded"] = json!(succeeded == 9);
    report["plan_complete"] = json!(explained == 3 && plan_complete);
    report["budget_exhausted"] = json!(budget_exhausted);
    report["localization_complete"] = json!(first_failure_stage.is_some() || succeeded == 9);
    match fatal { Some(error) => Err(error), None => Ok(()) }
}

fn shape_v7_original_staged_attempt(manager: &PostgresProcessManager, migrations: &MigrationSet,
    stages: &[ShapeV7Stage<'_>], report: &mut serde_json::Value) -> Result<(), serde_json::Value> {
    let catalog = manager.database_catalog().map_err(|error| shape_v7_runtime_failure("stage_catalog", &error))?;
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).map_err(|error| shape_v7_runtime_failure("stage_workspace_key", &error))?;
    let mut client = catalog.connect(&DatabaseTarget::workspace(&key)).map_err(|error| shape_v7_runtime_failure("stage_connect", &error))?;
    let result = (|| {
        let ordinary = shape_v7_timeouts(&mut client, "stage_ordinary_timeouts")?;
        report["ordinary_timeouts"] = json!(ordinary);
        if ordinary != ["5s", "2s", "10s"] { return Err(shape_v7_hold("stage_ordinary_timeouts", "original_connection_timeouts_changed")); }
        let before = shape_v7_preflight(&mut client, migrations, "stage_before")?;
        report["before"] = json!(&before);
        if !before.admitted() { return Err(shape_v7_hold("stage_before", "original_v6_uncommitted_v7_state_required")); }
        report["statistics_before"] = shape_v7_statistics(&mut client, "statistics_before")?;
        let mut tx = client.transaction().map_err(|error| shape_v7_db_failure("stage_transaction", &error))?;
        let attempt = (|| {
            tx.batch_execute("SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='0'; SET LOCAL idle_in_transaction_session_timeout='30s'")
                .map_err(|error| shape_v7_db_failure("stage_apply_configuration", &error))?;
            let locked: bool = tx.query_one("SELECT pg_try_advisory_xact_lock($1)", &[&90_421_017i64])
                .map_err(|error| shape_v7_db_failure("stage_migration_lock", &error))?.try_get(0)
                .map_err(|error| shape_v7_db_failure("stage_migration_lock", &error))?;
            if !locked { return Err(shape_v7_hold("stage_migration_lock", "original_migration_lock_busy")); }
            let locked_state = shape_v7_preflight(&mut tx, migrations, "stage_locked_before")?;
            report["locked_before"] = json!(&locked_state);
            if locked_state != before { return Err(shape_v7_hold("stage_locked_before", "preflight_changed_before_original_stages")); }
            let apply = shape_v7_timeouts(&mut tx, "stage_apply_timeouts")?;
            report["apply_timeouts"] = json!(apply);
            if apply != ["30s", "0", "30s"] { return Err(shape_v7_hold("stage_apply_timeouts", "original_apply_timeouts_not_installed")); }
            shape_v7_run_stages(&mut tx, stages, report)
        })();
        let rollback = tx.rollback().map_err(|error| shape_v7_db_failure("stage_rollback", &error));
        report["rollback"] = match &rollback { Ok(()) => json!({"ok":true}), Err(error) => json!({"ok":false,"error":error}) };
        rollback?;
        let after = shape_v7_preflight(&mut client, migrations, "stage_after_rollback")?;
        report["after_rollback"] = json!(&after);
        let restored = shape_v7_timeouts(&mut client, "stage_restored_timeouts")?;
        report["restored_timeouts"] = json!(restored);
        let verified = after == before && after.admitted() && restored == ordinary;
        report["rollback_verified"] = json!(verified);
        if !verified { return Err(shape_v7_hold("stage_after_rollback", "original_schema_history_or_timeouts_not_restored")); }
        report["statistics_after"] = shape_v7_statistics(&mut client, "statistics_after")?;
        attempt
    })();
    drop(client);
    result
}

#[test]
#[ignore = "one independently claimed retained synthetic v7 stage diagnostic; lossless original slices, estimated plans only, rollback and normal stop, no acceptance"]
fn diagnose_retained_shape_v7_original_stages_with_rollback_only() {
    use std::os::windows::fs::MetadataExt;
    use sha2::{Digest, Sha256};
    use yichen_postgres_runtime::{ClusterState, PostgresStartOutcome, PostgresStopOutcome};
    assert!(!cfg!(debug_assertions), "normal release planning harness only");
    assert_eq!(std::env::var("YICHEN_PLANNING_SHAPE_STAGE_DIAGNOSTIC_APPROVED").ok().as_deref(), Some("retained-a01-stages-rollback-only"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let validation = workspace.join(".validation/r10-20261016").canonicalize().unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_ROOT").expect("exact retained synthetic root")).canonicalize().unwrap();
    assert_eq!(root, validation.join("planning-shape-owned-a01"));
    let receipt = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_STAGE_DIAGNOSTIC_RECEIPT_ROOT").expect("fresh stage supervisor receipt")).canonicalize().unwrap();
    assert_eq!(receipt.parent(), Some(validation.as_path()));
    assert!(receipt.file_name().unwrap().to_str().unwrap().starts_with("planning-shape-v7-stage-diagnostic-"));
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("original admitted runtime")).canonicalize().unwrap();
    assert_eq!(runtime, workspace.join("build/yichen-r9-20261015-a04-native-assets/runtime/postgresql").canonicalize().unwrap());
    let cluster = root.join("cluster");
    for path in [&root, &receipt, &cluster] {
        for ancestor in path.ancestors() {
            assert_eq!(fs::symlink_metadata(ancestor).unwrap().file_attributes() & 0x400, 0, "no reparse fixture or receipt route");
        }
    }
    assert!(!cluster.join("postmaster.pid").exists(), "HOLD: never adopt an old running or unknown postmaster");
    assert_eq!(PostgresClusterInitializer::new(&runtime, &cluster).unwrap().inspect(), ClusterState::Ready);
    assert!(root.join("v7-original-batch-diagnostic-claimed.json").is_file(), "original whole-batch claim is preserved, never replayed");
    let baseline: serde_json::Value = serde_json::from_slice(&fs::read(validation.join("planning-shape-v7-diagnostic-a01/diagnostic.json")).unwrap()).unwrap();
    assert_eq!(baseline["diagnostic_capture_complete"], true);
    assert_eq!(baseline["original_batch"]["error"]["sqlstate"], "57014");
    assert_eq!(baseline["rollback"]["ok"], true);
    assert_eq!(baseline["formal_stop"]["outcome"], "stopped");
    assert_eq!(baseline["migration_sha256"], SHAPE_V7_ORIGINAL_SHA256);
    assert_eq!(baseline["migration_acceptance_passed"], false);
    let migrations = planning_migration_set().unwrap();
    assert_eq!(migrations.migrations().len(), 7);
    assert_eq!(migrations.migrations()[6].version(), 7);
    let checksum = format!("{:x}", Sha256::digest(SHAPE_V7_SQL.as_bytes()));
    assert_eq!(checksum, SHAPE_V7_ORIGINAL_SHA256);
    assert_eq!(checksum, migrations.migrations()[6].checksum());
    let stages = shape_v7_stages(SHAPE_V7_SQL).expect("nine unique, ordered, nonempty and lossless original top-level slices");
    shape_v7_write_report(&root.join("v7-original-stages-diagnostic-claimed.json"), &json!({"schema_version":1,
        "original_test_pid":std::process::id(),"receipt_root":receipt,"retained_root":root,
        "migration_sha256":checksum,"original_stages":shape_v7_stage_records(&stages),
        "one_attempt_only":true,"rollback_only":true,"whole_batch_replayed":false}));
    println!("planning_shape_v7_stage_diagnostic_claimed pid={} receipt={}", std::process::id(), receipt.display());
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    let mut report = json!({"schema_version":1,"synthetic_only":true,"retained_root":root,
        "migration_version":7,"migration_sha256":checksum,"migration_bytes":SHAPE_V7_SQL.len(),
        "stages":shape_v7_stage_records(&stages),"original_stage_dispatch_count":0,
        "first_failure_stage":null,"first_failure_phase":null,"all_stages_executed":false,
        "all_stages_succeeded":false,"plan_complete":false,"budget_exhausted":false,
        "dispatch_budget_seconds":45,"server_statement_timeout":"30s","outer_acceptance_seconds":120,
        "statistics_observation_only":true,"statistics_or_planner_intervention":false,
        "schema_history_timeouts_only_readback":true,"cluster_bytes_caches_or_statistics_unchanged_not_claimed":true,
        "whole_batch_replayed":false,"registry_writes":false,"commit_attempted":false,
        "rollback_verified":false,"formal_stop_verified":false,"diagnostic_capture_complete":false,
        "migration_acceptance_passed":false,"tree_read_acceptance_passed":false,"cleanup_performed":false});
    let start = manager.start();
    let started = matches!(&start, Ok(PostgresStartOutcome::Started { .. }));
    report["owned_postmaster_pid"] = json!(manager.snapshot().operating_system_pid);
    match &start {
        Ok(PostgresStartOutcome::Started { .. }) => report["start"] = json!({"outcome":"started_original_cluster"}),
        Ok(PostgresStartOutcome::AlreadyRunning { .. }) => {
            report["start"] = shape_v7_hold("stage_start", "unexpected_running_postmaster_preserved");
            shape_v7_write_report(&receipt.join("stage-diagnostic.json"), &report);
            std::mem::forget(manager);
            panic!("HOLD: raced unowned retained postmaster preserved; no stage SQL or stop");
        },
        Err(error) => report["start"] = shape_v7_runtime_failure("stage_start", error),
    }
    let diagnostic = if started { shape_v7_original_staged_attempt(&manager, &migrations, &stages, &mut report) }
        else { Err(shape_v7_hold("stage_start", "original_cluster_not_started")) };
    if let Err(error) = &diagnostic { report["diagnostic_failure"] = error.clone(); }
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    report["formal_stop"] = match &stopped {
        Ok(PostgresStopOutcome::Stopped) => json!({"outcome":"stopped"}),
        Ok(PostgresStopOutcome::AlreadyStopped) => json!({"outcome":"already_stopped"}),
        Err(error) => shape_v7_runtime_failure("stage_formal_stop", error),
    };
    let formal_stop = started && matches!(stopped, Ok(PostgresStopOutcome::Stopped)) && !cluster.join("postmaster.pid").exists();
    report["formal_stop_verified"] = json!(formal_stop);
    report["postmaster_pid_file_absent"] = json!(!cluster.join("postmaster.pid").exists());
    let complete = diagnostic.is_ok() && formal_stop && report["rollback_verified"] == true;
    report["diagnostic_capture_complete"] = json!(complete);
    shape_v7_write_report(&receipt.join("stage-diagnostic.json"), &report);
    assert!(complete, "HOLD: retained stage diagnostic incomplete; no retry, full-batch replay, cleanup or migration PASS");
}

#[test]
fn shape_v7_stage_slices_are_nine_lossless_original_boundaries_with_intact_procedural_bodies() {
    use sha2::{Digest, Sha256};
    let stages = shape_v7_stages(SHAPE_V7_SQL).unwrap();
    assert_eq!(stages.len(), 9);
    assert_eq!(stages.iter().map(|stage| stage.sql).collect::<String>(), SHAPE_V7_SQL);
    assert_eq!(format!("{:x}", Sha256::digest(SHAPE_V7_SQL.as_bytes())), SHAPE_V7_ORIGINAL_SHA256);
    assert_eq!(stages.iter().filter(|stage| stage.explain).map(|stage| stage.index).collect::<Vec<_>>(), [4, 5, 7]);
    assert!(stages[0].sql.contains("DO $$") && stages[0].sql.contains("END $$;"));
    assert!(stages[7].sql.contains("CREATE FUNCTION yichen_planning.guard_task_projection()") && stages[7].sql.contains("END $$;"));
    assert!(stages[0].sql.matches(';').count() > 2 && stages[7].sql.matches(';').count() > 10);
    for pair in stages.windows(2) { assert_eq!(pair[0].end, pair[1].start); }
    assert_eq!(stages[0].start, 0);
    assert_eq!(stages[8].end, SHAPE_V7_SQL.len());
}

#[test]
fn shape_v7_stage_source_rejects_missing_duplicate_reordered_or_empty_boundaries() {
    let sort = SHAPE_V7_STAGE_MARKERS[1].1;
    let table = SHAPE_V7_STAGE_MARKERS[2].1;
    assert!(shape_v7_stages(&SHAPE_V7_SQL.replacen(sort, "-- missing fixed marker ", 1)).is_err());
    assert!(shape_v7_stages(&format!("{sort}{SHAPE_V7_SQL}")).is_err());
    let reordered = SHAPE_V7_SQL.replacen(sort, "__known_stage_swap__", 1)
        .replacen(table, sort, 1).replacen("__known_stage_swap__", table, 1);
    assert!(shape_v7_stages(&reordered).is_err());
    let stages = shape_v7_stages(SHAPE_V7_SQL).unwrap();
    assert!(shape_v7_stages(&SHAPE_V7_SQL[stages[1].start..]).is_err());
}

#[test]
fn shape_v7_stage_plan_projection_omits_private_text_and_maps_unknown_tags_to_fixed_other() {
    let raw = json!([{"Plan":{"Node Type":"Nested Loop","Join Type":"Inner","CTE Name":"nodes",
        "Startup Cost":1.5,"Total Cost":20,"Plan Rows":3,"Plan Width":8,"Parallel Aware":false,"Async Capable":false,
        "Relation Name":"PRIVATE_RELATION","Alias":"PRIVATE_ALIAS","Output":["PRIVATE_OUTPUT"],"Filter":"PRIVATE_FILTER",
        "Plans":[{"Node Type":"PRIVATE_CUSTOM_NODE","Join Type":"PRIVATE_JOIN","CTE Name":"PRIVATE_CTE",
            "Parent Relationship":"PRIVATE_RELATIONSHIP","Index Cond":"PRIVATE_EXPRESSION","Plan Rows":2}]},
        "Query Text":"PRIVATE_SQL","Parameters":"PRIVATE_PARAMETER"}]);
    let plan = shape_v7_sanitize_plan(&raw).unwrap();
    assert_eq!(plan.nodes.len(), 2);
    assert_eq!(plan.nodes[0].node_type, "Nested Loop");
    assert_eq!(plan.nodes[0].cte, Some("nodes"));
    assert_eq!(plan.nodes[1].node_type, "other");
    assert_eq!(plan.nodes[1].parent_ordinal, Some(0));
    assert_eq!(plan.nodes[1].parent_relationship, Some("other"));
    assert!(plan.unknown_mapping && !plan.truncated);
    let encoded = serde_json::to_string(&plan).unwrap();
    assert!(!encoded.contains("PRIVATE"));
    for field in ["Output", "Filter", "Index Cond", "Query Text", "Parameters", "Relation Name", "Alias"] {
        assert!(!encoded.contains(field));
    }
}

#[test]
fn shape_v7_stage_plan_limits_depth_nodes_and_bytes_and_rejects_bad_metadata_without_raw_values() {
    let wide = json!([{"Plan":{"Node Type":"Append","Plans":(0..600).map(|_| json!({"Node Type":"Result"})).collect::<Vec<_>>()}}]);
    let plan = shape_v7_sanitize_plan(&wide).unwrap();
    assert!(plan.truncated && plan.nodes.len() <= 512);
    assert!(serde_json::to_vec(&plan).unwrap().len() <= 64 * 1024);
    let mut node = json!({"Node Type":"Result"});
    for _ in 0..40 { node = json!({"Node Type":"Materialize","Plans":[node]}); }
    let plan = shape_v7_sanitize_plan(&json!([{"Plan":node}])).unwrap();
    assert!(plan.truncated && plan.nodes.iter().all(|node| node.depth <= 32));
    for node in [json!({"Node Type":"Result","Startup Cost":"PRIVATE_NUMBER"}),
        json!({"Node Type":"Result","Parallel Aware":"PRIVATE_BOOL"}),
        json!({"Node Type":"Result","Plans":"PRIVATE_CHILDREN"})] {
        let error = shape_v7_sanitize_plan(&json!([{"Plan":node}])).err().unwrap();
        assert!(!serde_json::to_string(&error).unwrap().contains("PRIVATE"));
    }
}

#[test]
fn shape_v7_stage_cancellation_reason_is_an_exact_fixed_enum_and_never_message_text() {
    for (state, message, expected) in [
        (Some("57014"), Some("canceling statement due to statement timeout"), Some("statement_timeout")),
        (Some("57014"), Some("canceling statement due to user request"), Some("user_request")),
        (Some("57014"), Some("PRIVATE localized or unfamiliar message"), Some("unknown")),
        (Some("57014"), None, Some("unknown")),
        (Some("P0001"), Some("PRIVATE contents"), None),
    ] {
        let actual = shape_v7_cancellation_reason(state, message);
        assert_eq!(actual, expected);
        assert!(!serde_json::to_string(&json!({"cancellation":actual})).unwrap().contains("PRIVATE"));
    }
}

#[test]
fn shape_v7_stage_budget_marks_only_unattempted_work_without_overwriting_an_estimated_plan() {
    let stages = shape_v7_stages(SHAPE_V7_SQL).unwrap();
    let mut records = shape_v7_stage_records(&stages);
    for record in records.iter_mut().take(3) { record["execute"]["outcome"] = json!("succeeded_before_rollback"); }
    records[3]["explain"]["outcome"] = json!("estimated_only");
    shape_v7_mark_budget(&mut records, &stages, 3);
    assert_eq!(records[2]["execute"]["outcome"], "succeeded_before_rollback");
    assert_eq!(records[3]["explain"]["outcome"], "estimated_only");
    assert_eq!(records[3]["execute"]["outcome"], "diagnostic_budget_exhausted");
    assert_eq!(records[4]["explain"]["outcome"], "diagnostic_budget_exhausted");
    assert_eq!(records[5]["explain"]["outcome"], "not_applicable");
    assert_eq!(records[8]["execute"]["outcome"], "diagnostic_budget_exhausted");
}

type ShapeAnalyzeHistory = Vec<(i32, String, String)>;

fn shape_analyze_history_matches(history: &ShapeAnalyzeHistory, migrations: &MigrationSet, count: usize) -> bool {
    count <= migrations.migrations().len() && history.len() == count
        && history.iter().zip(migrations.migrations()).all(|((version, checksum, applied_at), expected)|
            u32::try_from(*version).ok() == Some(expected.version())
                && checksum == expected.checksum() && !applied_at.is_empty())
}

fn shape_analyze_history(client: &mut postgres::Client, migrations: &MigrationSet, count: usize,
    phase: &'static str) -> Result<ShapeAnalyzeHistory, serde_json::Value> {
    let rows = client.query("SELECT version,checksum::text,applied_at::text
        FROM yichen_runtime.schema_migrations WHERE module_name=$1 ORDER BY version",
        &[&migrations.module().as_str()]).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let history = rows.iter().map(|row| Ok((
        row.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?,
        row.try_get(1).map_err(|error| shape_v7_db_failure(phase, &error))?,
        row.try_get(2).map_err(|error| shape_v7_db_failure(phase, &error))?,
    ))).collect::<Result<ShapeAnalyzeHistory, serde_json::Value>>()?;
    if !shape_analyze_history_matches(&history, migrations, count) {
        return Err(shape_v7_hold(phase, "exact_original_migration_history_required"));
    }
    Ok(history)
}

#[derive(serde::Serialize)]
struct ShapeAnalyzeSeedFacts {
    item_rows: i64,
    matching_original_seed_rows: i64,
    scope_rows: i64,
    unchanged_original_scope_rows: i64,
    completion_rows: i64,
    receipt_rows: i64,
}
impl ShapeAnalyzeSeedFacts {
    fn original_items_and_scopes_match(&self) -> bool {
        self.item_rows == 10_000 && self.matching_original_seed_rows == 10_000
            && self.scope_rows == 2 && self.unchanged_original_scope_rows == 2
    }
}

fn shape_analyze_seed_facts(client: &mut postgres::Client, phase: &'static str)
    -> Result<ShapeAnalyzeSeedFacts, serde_json::Value> {
    let row = client.query_one("WITH expected(scope_id,item_id,parent_task_id,title) AS (
        SELECT 'shape-deep','deep-'||n,CASE WHEN n=1 THEN NULL ELSE 'deep-'||(n-1) END,'synthetic deep'
            FROM generate_series(1,5000) n
        UNION ALL
        SELECT 'shape-star','star-'||n,CASE WHEN n=1 THEN NULL ELSE 'star-1' END,'synthetic star'
            FROM generate_series(1,5000) n)
        SELECT (SELECT count(*) FROM yichen_planning.items),
            (SELECT count(*) FROM expected e JOIN yichen_planning.items i USING(scope_id,item_id)
                WHERE i.parent_task_id IS NOT DISTINCT FROM e.parent_task_id AND i.title=e.title
                    AND i.kind='task' AND i.notes='' AND i.task_status='todo'
                    AND i.created_at_unix_ms=1790841600000 AND i.updated_at_unix_ms=1790841600000
                    AND i.revision=1 AND i.sort_value=9223372036854775807
                    AND i.archived_at_unix_ms IS NULL AND i.completed_at_unix_ms IS NULL AND i.body=''),
            (SELECT count(*) FROM yichen_planning.scope_state),
            (SELECT count(*) FROM yichen_planning.scope_state
                WHERE scope_id IN ('shape-deep','shape-star') AND change_cursor=0),
            (SELECT count(*) FROM yichen_planning.task_completion_state),
            (SELECT count(*) FROM yichen_planning.operations)", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    Ok(ShapeAnalyzeSeedFacts {
        item_rows: row.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?,
        matching_original_seed_rows: row.try_get(1).map_err(|error| shape_v7_db_failure(phase, &error))?,
        scope_rows: row.try_get(2).map_err(|error| shape_v7_db_failure(phase, &error))?,
        unchanged_original_scope_rows: row.try_get(3).map_err(|error| shape_v7_db_failure(phase, &error))?,
        completion_rows: row.try_get(4).map_err(|error| shape_v7_db_failure(phase, &error))?,
        receipt_rows: row.try_get(5).map_err(|error| shape_v7_db_failure(phase, &error))?,
    })
}

fn shape_analyze_projection(client: &mut postgres::Client) -> Result<serde_json::Value, serde_json::Value> {
    let phase = "analyze_comparison_projection";
    let row = client.query_one("SELECT count(*),
        count(*) FILTER(WHERE p.scope_id='shape-deep'),count(*) FILTER(WHERE p.scope_id='shape-star'),
        COALESCE(bool_and(
            p.child_count=CASE WHEN p.scope_id='shape-deep' THEN CASE WHEN p.task_id='deep-5000' THEN 0 ELSE 1 END
                WHEN p.scope_id='shape-star' THEN CASE WHEN p.task_id='star-1' THEN 4999 ELSE 0 END ELSE -1 END
            AND p.child_total_leaf_tasks=CASE WHEN p.scope_id='shape-deep' THEN CASE WHEN p.task_id='deep-5000' THEN 0 ELSE 1 END
                WHEN p.scope_id='shape-star' THEN CASE WHEN p.task_id='star-1' THEN 4999 ELSE 0 END ELSE -1 END
            AND p.child_completed_leaf_tasks=0 AND p.completed_leaf_tasks=0
            AND p.total_leaf_tasks=CASE WHEN p.scope_id='shape-deep' THEN 1
                WHEN p.scope_id='shape-star' THEN CASE WHEN p.task_id='star-1' THEN 4999 ELSE 1 END ELSE -1 END
            AND NOT p.effectively_archived AND p.fallback_completed_at_unix_ms IS NULL),false),
        NOT EXISTS(SELECT 1 FROM yichen_planning.items i LEFT JOIN yichen_planning.task_projection q
            ON q.scope_id=i.scope_id AND q.task_id=i.item_id WHERE i.kind='task' AND q.task_id IS NULL),
        (SELECT count(*) FROM yichen_planning.task_completion_state
            WHERE fingerprint='projection-v7' AND completed_since_unix_ms IS NULL)
        FROM yichen_planning.task_projection p", &[])
        .map_err(|error| shape_v7_db_failure(phase, &error))?;
    let rows: i64 = row.try_get(0).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let deep: i64 = row.try_get(1).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let star: i64 = row.try_get(2).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let progress: bool = row.try_get(3).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let complete_keys: bool = row.try_get(4).map_err(|error| shape_v7_db_failure(phase, &error))?;
    let new_clocks: i64 = row.try_get(5).map_err(|error| shape_v7_db_failure(phase, &error))?;
    Ok(json!({"rows":rows,"deep_rows":deep,"star_rows":star,"all_original_item_keys_present":complete_keys,
        "all_expected_todo_progress_matches":progress,"new_projection_v7_null_completion_rows":new_clocks,
        "passed":rows==10_000 && deep==5_000 && star==5_000 && progress && complete_keys && new_clocks==10_000}))
}

fn shape_analyze_tree_valid(shape: &str, root: &str, items: usize, unique_ids: usize, milliseconds: u128) -> bool {
    matches!(shape, "star" | "deep") && items == 5_000 && unique_ids == 5_000
        && root == format!("{shape}-1") && milliseconds < 5_000
}

fn shape_analyze_write_tree(path: &std::path::Path, tree: &impl serde::Serialize) -> Result<(), serde_json::Value> {
    let io = |error: std::io::Error| json!({"phase":"analyze_comparison_tree_receipt",
        "kind":"owned_receipt_io_error","io_kind":format!("{:?}",error.kind())});
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(io)?;
    serde_json::to_writer(&mut file, tree)
        .map_err(|_| shape_v7_hold("analyze_comparison_tree_receipt", "synthetic_tree_serialization_failed"))?;
    file.flush().map_err(io)?;
    file.sync_all().map_err(io)
}

fn shape_analyze_comparison(manager: &PostgresProcessManager, migrations: &MigrationSet,
    root: &std::path::Path, report: &mut serde_json::Value) -> Result<(), serde_json::Value> {
    use yichen_postgres_runtime::DatabaseProvisionOutcome;
    let catalog = manager.database_catalog().map_err(|error| shape_v7_runtime_failure("analyze_catalog", &error))?;
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).map_err(|error| shape_v7_runtime_failure("analyze_key", &error))?;
    let target = DatabaseTarget::workspace(&key);
    let provision = catalog.ensure_workspace_database(&key).map_err(|error| shape_v7_runtime_failure("analyze_database", &error))?;
    if provision != DatabaseProvisionOutcome::Created {
        return Err(shape_v7_hold("analyze_database", "fresh_synthetic_workspace_database_required"));
    }
    report["fresh_workspace_database_created"] = json!(true);
    let v6 = MigrationSet::new(migrations.module().clone(), migrations.migrations()[..6].to_vec())
        .map_err(|error| shape_v7_runtime_failure("analyze_v6_set", &error))?;
    report["v6_setup_apply_call_count"] = json!(1);
    let v6_started = Instant::now();
    let setup = catalog.apply_migrations(&target, &v6);
    report["v6_setup_apply_elapsed_ms"] = json!(v6_started.elapsed().as_millis());
    let setup = setup.map_err(|error| shape_v7_runtime_failure("analyze_v6_setup", &error))?;
    if setup.module.as_str() != migrations.module().as_str() || setup.previous_version != 0
        || setup.current_version != 6 || setup.applied_versions != [1,2,3,4,5,6] {
        return Err(shape_v7_hold("analyze_v6_setup", "original_six_migrations_must_apply_once_on_empty_database"));
    }
    let mut seed = catalog.connect(&target).map_err(|error| shape_v7_runtime_failure("analyze_seed_connect", &error))?;
    let ordinary = shape_v7_timeouts(&mut seed, "analyze_ordinary_timeouts")?;
    report["ordinary_timeouts"] = json!(ordinary);
    if ordinary != ["5s","2s","10s"] {
        return Err(shape_v7_hold("analyze_ordinary_timeouts", "original_connection_timeouts_changed"));
    }
    report["original_seed_batch_call_count"] = json!(1);
    seed.batch_execute(SHAPE_V6_SEED_SQL).map_err(|error| shape_v7_db_failure("analyze_original_seed", &error))?;
    let before = shape_analyze_seed_facts(&mut seed, "analyze_seed_before")?;
    report["seed_before"] = json!(&before);
    if !before.original_items_and_scopes_match() || before.completion_rows != 0 || before.receipt_rows != 0 {
        return Err(shape_v7_hold("analyze_seed_before", "original_seed_requires_exact_items_and_no_preexisting_clocks_or_receipts"));
    }
    let before_history = shape_analyze_history(&mut seed, migrations, 6, "analyze_history_before")?;
    report["original_v6_records"] = json!(before_history.iter().map(|(version,checksum,_)|
        json!({"version":version,"checksum":checksum})).collect::<Vec<_>>());
    let preflight = shape_v7_preflight(&mut seed, migrations, "analyze_preflight")?;
    report["before"] = json!(&preflight);
    if !preflight.admitted() { return Err(shape_v7_hold("analyze_preflight", "fresh_exact_v6_state_required")); }
    report["statistics_before_analyze"] = shape_v7_statistics(&mut seed, "analyze_statistics_before")?;
    report["explicit_analyze_call_count"] = json!(1);
    let analyze_started = Instant::now();
    // The sole experimental intervention is committed statistics preparation on
    // this new seed, with the ordinary 5s connection unchanged. No planner knobs.
    let analyzed = seed.batch_execute("ANALYZE yichen_planning.items");
    report["explicit_analyze_elapsed_ms"] = json!(analyze_started.elapsed().as_millis());
    match analyzed {
        Ok(()) => report["explicit_analyze_succeeded"] = json!(true),
        Err(error) => return Err(shape_v7_db_failure("analyze_items", &error)),
    }
    report["statistics_after_analyze"] = shape_v7_statistics(&mut seed, "analyze_statistics_after")?;
    let unchanged_timeouts = shape_v7_timeouts(&mut seed, "analyze_unchanged_timeouts")?;
    report["after_analyze_timeouts"] = json!(unchanged_timeouts);
    if unchanged_timeouts != ordinary {
        return Err(shape_v7_hold("analyze_unchanged_timeouts", "original_connection_timeouts_changed"));
    }
    drop(seed);

    report["standard_full_apply_call_count"] = json!(1);
    let apply_started = Instant::now();
    let applied = catalog.apply_migrations(&target, migrations);
    report["standard_full_apply_elapsed_ms"] = json!(apply_started.elapsed().as_millis());
    let applied = match applied {
        Ok(applied) => applied,
        Err(error) => {
            let mut safe = shape_v7_runtime_failure("analyze_standard_full_apply", &error);
            // The public catalog intentionally erases DbError. Never replay raw
            // SQL or infer SQLSTATE from an error kind to fill this evidence gap.
            safe["sqlstate"] = json!(null);
            safe["sqlstate_available"] = json!(false);
            safe["detail_visibility"] = json!("public_catalog_returns_runtime_kind_only");
            report["standard_full_apply"] = json!({"outcome":"failed","error":safe});
            let readback = (|| {
                let mut client = catalog.connect(&target).map_err(|error| shape_v7_runtime_failure("analyze_failed_readback_connect", &error))?;
                let state = shape_v7_preflight(&mut client, migrations, "analyze_failed_readback")?;
                let seed_facts = shape_analyze_seed_facts(&mut client, "analyze_failed_seed_readback")?;
                let history = shape_analyze_history(&mut client, migrations, 6, "analyze_failed_history")?;
                let original_data_unchanged = seed_facts.original_items_and_scopes_match()
                    && seed_facts.completion_rows == before.completion_rows && seed_facts.receipt_rows == before.receipt_rows;
                Ok::<_,serde_json::Value>(json!({"state":state,"original_v6_records_unchanged":history==before_history,
                    "seed_facts":seed_facts,"original_seed_clocks_and_receipts_unchanged":original_data_unchanged}))
            })();
            report["failed_apply_readback"] = match readback {
                Ok(facts) => json!({"captured":true,"facts":facts}),
                Err(error) => json!({"captured":false,"error":error}),
            };
            return Err(safe);
        },
    };
    report["standard_full_apply"] = json!({"outcome":"succeeded","previous_version":applied.previous_version,
        "current_version":applied.current_version,"applied_versions":applied.applied_versions});
    if applied.module.as_str() != migrations.module().as_str() || applied.previous_version != 6
        || applied.current_version != 7 || applied.applied_versions != [7] {
        return Err(shape_v7_hold("analyze_standard_full_apply", "standard_full_apply_must_register_only_original_v7"));
    }
    let mut client = catalog.connect(&target).map_err(|error| shape_v7_runtime_failure("analyze_verify_connect", &error))?;
    let history = shape_analyze_history(&mut client, migrations, 7, "analyze_history_after")?;
    let history_unchanged = history.starts_with(&before_history);
    report["original_v6_records_unchanged"] = json!(history_unchanged);
    report["registered_migrations"] = json!(history.iter().map(|(version,checksum,_)|
        json!({"version":version,"checksum":checksum})).collect::<Vec<_>>());
    let after = shape_analyze_seed_facts(&mut client, "analyze_seed_after")?;
    report["seed_after"] = json!(&after);
    let projection = shape_analyze_projection(&mut client)?;
    let projection_passed = projection["passed"] == true;
    report["projection"] = projection;
    let clocks_preserved = before.completion_rows == 0 && after.completion_rows == 10_000 && projection_passed;
    let receipts_preserved = before.receipt_rows == 0 && after.receipt_rows == 0;
    report["original_v6_completion_rows_preserved"] = json!(clocks_preserved);
    report["original_v6_completion_preservation_basis"] = json!("original_seed_had_zero_v6_clocks_all_after_rows_are_new_projection_v7_null_clocks");
    report["original_receipt_rows_before"] = json!(before.receipt_rows);
    report["original_receipt_rows_after"] = json!(after.receipt_rows);
    report["original_receipts_preserved"] = json!(receipts_preserved);
    let migration_passed = history_unchanged && after.original_items_and_scopes_match()
        && clocks_preserved && receipts_preserved && projection_passed;
    report["migration_acceptance_passed"] = json!(migration_passed);
    if !migration_passed { return Err(shape_v7_hold("analyze_migration_verification", "original_history_seed_projection_or_receipts_not_preserved")); }
    let read_timeouts = shape_v7_timeouts(&mut client, "analyze_read_timeouts")?;
    report["tree_read_timeouts"] = json!(read_timeouts);
    if read_timeouts != ordinary { return Err(shape_v7_hold("analyze_read_timeouts", "original_five_second_read_connection_required")); }
    let service = PostgresPlanningService::new(client);
    let mut trees_passed = true;
    for (slot, shape) in ["star","deep"].into_iter().enumerate() {
        let scope = PlanningScope::new(format!("shape-{shape}"))
            .map_err(|_| shape_v7_hold("analyze_tree_scope", "fixed_synthetic_scope_invalid"))?;
        report["original_tree_read_call_count"] = json!(slot+1);
        let started = Instant::now();
        let tree = service.task_tree_get(&scope, PlanningTaskTreeGetRequest { task_id: format!("{shape}-5000") });
        let milliseconds = started.elapsed().as_millis();
        report["tree_reads"][slot] = match tree {
            Ok(tree) => {
                let ids: std::collections::BTreeSet<_> = tree.items.iter().map(|item| &item.item_id).collect();
                let valid = shape_analyze_tree_valid(shape, &tree.root_task_id, tree.items.len(), ids.len(), milliseconds);
                let stored = shape_analyze_write_tree(&root.join(format!("{shape}-tree.json")), &tree);
                let receipt_stored = stored.is_ok();
                let receipt_error = stored.err();
                trees_passed &= valid && receipt_stored;
                json!({"shape":shape,"requested_leaf":format!("{shape}-5000"),"outcome":"returned",
                    "milliseconds":milliseconds,"items":tree.items.len(),"unique_ids":ids.len(),"root":tree.root_task_id,
                    "within_original_five_seconds":milliseconds<5_000,"original_tree_result_valid":valid,
                    "receipt_stored":receipt_stored,"receipt_error":receipt_error,"passed":valid && receipt_stored})
            },
            Err(error) => {
                trees_passed = false;
                json!({"shape":shape,"requested_leaf":format!("{shape}-5000"),"outcome":"failed",
                    "milliseconds":milliseconds,"error_kind":format!("{:?}",error.kind()),
                    "sqlstate":null,"sqlstate_available":false,"passed":false})
            },
        };
    }
    drop(service);
    report["tree_read_acceptance_passed"] = json!(trees_passed);
    if trees_passed { Ok(()) } else { Err(shape_v7_hold("analyze_tree_reads", "original_full_tree_or_five_second_contract_failed")) }
}

#[test]
#[ignore = "fresh owned shape-a02 seed only; one explicit ANALYZE then complete standard immutable migrations and two original 5s tree reads; no production hook admission"]
fn full_tree_reads_after_one_explicit_analyze_compare_fresh_deep_and_star_under_original_timeout() {
    use std::os::windows::fs::MetadataExt;
    use sha2::{Digest, Sha256};
    use yichen_postgres_runtime::{ClusterInitOutcome, PostgresStartOutcome, PostgresStopOutcome};
    assert!(!cfg!(debug_assertions), "normal release planning harness only");
    assert_eq!(std::env::var("YICHEN_PLANNING_SHAPE_ANALYZE_COMPARISON_APPROVED").ok().as_deref(),
        Some("fresh-a02-one-analyze-original-migrations"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let validation = workspace.join(".validation/r10-20261016").canonicalize().unwrap();
    let expected = validation.join("planning-shape-owned-a02-analyze-comparison");
    let supplied = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_ROOT").expect("exact fresh comparison root"));
    assert_eq!(supplied.file_name(), expected.file_name());
    assert_eq!(supplied.parent().unwrap().canonicalize().unwrap(), validation);
    let receipt = PathBuf::from(std::env::var_os("YICHEN_PLANNING_SHAPE_ANALYZE_COMPARISON_RECEIPT_ROOT")
        .expect("fresh comparison supervisor receipt")).canonicalize().unwrap();
    assert_eq!(receipt.parent(), Some(validation.as_path()));
    let receipt_name = receipt.file_name().unwrap().to_str().unwrap();
    assert!(receipt_name.starts_with("planning-shape-analyze-comparison-") && receipt_name.len() <= 100
        && receipt_name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'));
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("original admitted A04 runtime"))
        .canonicalize().unwrap();
    assert_eq!(runtime, workspace.join("build/yichen-r9-20261015-a04-native-assets/runtime/postgresql").canonicalize().unwrap());
    for path in [validation.as_path(), receipt.as_path(), runtime.as_path(), supplied.parent().unwrap()] {
        for ancestor in path.ancestors() {
            assert_eq!(fs::symlink_metadata(ancestor).unwrap().file_attributes() & 0x400, 0, "no reparse fixture, runtime or receipt route");
        }
    }
    let migrations = planning_migration_set().expect("compiled original migration set");
    assert_eq!(migrations.migrations().len(), 7);
    let checksum = format!("{:x}", Sha256::digest(SHAPE_V7_SQL.as_bytes()));
    assert_eq!(checksum, SHAPE_V7_ORIGINAL_SHA256);
    assert_eq!(checksum, migrations.migrations()[6].checksum());
    let root = expected;
    fs::create_dir(&root).expect("fresh owned comparison only; never overwrite, copy, restart or retry old fixture");
    assert_eq!(fs::symlink_metadata(&root).unwrap().file_attributes() & 0x400, 0);
    let cluster = root.join("cluster");
    let seed_checksum = format!("{:x}", Sha256::digest(SHAPE_V6_SEED_SQL.as_bytes()));
    shape_v7_write_report(&root.join("analyze-comparison-claimed.json"), &json!({"schema_version":1,
        "original_test_pid":std::process::id(),"fixture_root":root,"receipt_root":receipt,"cluster":cluster,
        "runtime":runtime,"migration_sha256":checksum,"seed_sql_sha256":seed_checksum,
        "fresh_initialization_only":true,"one_explicit_analyze_only":true,"one_full_standard_apply_only":true,
        "old_cluster_access_or_copy":false,"post_test_cleanup_performed":false}));
    let mut report = json!({"schema_version":1,"synthetic_only":true,"fixture_root":root,"cluster":cluster,
        "runtime":runtime,"migration_version":7,"migration_sha256":checksum,"migration_bytes":SHAPE_V7_SQL.len(),
        "original_seed_sql_sha256":seed_checksum,"original_seed_sql_bytes":SHAPE_V6_SEED_SQL.len(),
        "original_seed_source_reused_not_database_copied":true,"old_cluster_access_or_copy":false,
        "v6_setup_apply_call_count":0,"original_seed_batch_call_count":0,"explicit_analyze_call_count":0,
        "explicit_analyze_succeeded":false,"statistics_rollback_claimed":false,"planner_knobs_changed":false,
        "standard_full_apply_call_count":0,"original_tree_read_call_count":0,
        "tree_reads":[{"shape":"star","outcome":"not_attempted"},{"shape":"deep","outcome":"not_attempted"}],
        "migration_acceptance_passed":false,"tree_read_acceptance_passed":false,"comparison_passed":false,
        "formal_stop_verified":false,"comparison_capture_complete":false,
        "production_hook_authorized":false,"production_repair_proven":false,
        "cluster_retained":true,"post_test_cleanup_performed":false});
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("fixed synthetic credential is valid");
    let initialized = PostgresClusterInitializer::new(&runtime, &cluster).and_then(|initializer| initializer.initialize(&credential));
    match initialized {
        Ok(ClusterInitOutcome::Created) => report["initialize"] = json!({"outcome":"created_fresh_cluster"}),
        Ok(ClusterInitOutcome::AlreadyReady) => {
            report["initialize"] = shape_v7_hold("analyze_initialize", "unexpected_existing_cluster_preserved");
            shape_v7_write_report(&receipt.join("analyze-comparison.json"), &report);
            panic!("HOLD: new comparison cannot adopt or restart an existing cluster");
        },
        Err(error) => {
            report["initialize"] = shape_v7_runtime_failure("analyze_initialize", &error);
            shape_v7_write_report(&receipt.join("analyze-comparison.json"), &report);
            panic!("HOLD: fresh comparison initialization failed; retain resources without retry");
        },
    }
    let mut manager = match PostgresProcessManager::new(&runtime, &cluster, credential) {
        Ok(manager) => manager,
        Err(error) => {
            report["manager"] = shape_v7_runtime_failure("analyze_manager", &error);
            shape_v7_write_report(&receipt.join("analyze-comparison.json"), &report);
            panic!("HOLD: fresh comparison manager unavailable; no retry or cleanup");
        },
    };
    let start = manager.start();
    let started = matches!(&start, Ok(PostgresStartOutcome::Started { .. }));
    report["owned_postmaster_pid"] = json!(manager.snapshot().operating_system_pid);
    match &start {
        Ok(PostgresStartOutcome::Started { .. }) => report["start"] = json!({"outcome":"started_fresh_cluster"}),
        Ok(PostgresStartOutcome::AlreadyRunning { .. }) => {
            report["start"] = shape_v7_hold("analyze_start", "unexpected_running_postmaster_preserved");
            std::mem::forget(manager);
            shape_v7_write_report(&receipt.join("analyze-comparison.json"), &report);
            panic!("HOLD: raced unowned postmaster preserved; no comparison SQL or stop");
        },
        Err(error) => report["start"] = shape_v7_runtime_failure("analyze_start", error),
    }
    let comparison = if started { shape_analyze_comparison(&manager, &migrations, &root, &mut report) }
        else { Err(shape_v7_hold("analyze_start", "fresh_cluster_not_started")) };
    if let Err(error) = &comparison { report["comparison_failure"] = error.clone(); }
    // All comparison clients/services are dropped before the ordinary manager
    // stop. The wrapper adds no kill, retry, raw SQL replay or cleanup fallback.
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    report["formal_stop"] = match &stopped {
        Ok(PostgresStopOutcome::Stopped) => json!({"outcome":"stopped"}),
        Ok(PostgresStopOutcome::AlreadyStopped) => json!({"outcome":"already_stopped"}),
        Err(error) => shape_v7_runtime_failure("analyze_formal_stop", error),
    };
    let formal_stop = started && matches!(&stopped, Ok(PostgresStopOutcome::Stopped)) && !cluster.join("postmaster.pid").exists();
    if stopped.is_err() { std::mem::forget(manager); }
    report["formal_stop_verified"] = json!(formal_stop);
    report["postmaster_pid_file_absent"] = json!(!cluster.join("postmaster.pid").exists());
    report["comparison_capture_complete"] = json!(started && formal_stop);
    let passed = comparison.is_ok() && formal_stop && report["migration_acceptance_passed"] == true
        && report["tree_read_acceptance_passed"] == true && report["explicit_analyze_call_count"] == 1
        && report["standard_full_apply_call_count"] == 1 && report["original_tree_read_call_count"] == 2;
    report["comparison_passed"] = json!(passed);
    shape_v7_write_report(&receipt.join("analyze-comparison.json"), &report);
    eprintln!("planning_shape_analyze_comparison_evidence={} fixture={}", receipt.display(), root.display());
    assert!(passed, "retain actual fresh comparison failure; no retry, timeout increase, old fixture replay or production hook acceptance");
}

#[test]
fn shape_analyze_comparison_tree_acceptance_requires_both_full_unique_shape_and_original_five_seconds() {
    for shape in ["star","deep"] {
        assert!(shape_analyze_tree_valid(shape, &format!("{shape}-1"), 5_000, 5_000, 4_999));
        assert!(!shape_analyze_tree_valid(shape, &format!("{shape}-1"), 5_000, 5_000, 5_000));
        assert!(!shape_analyze_tree_valid(shape, &format!("{shape}-1"), 5_000, 4_999, 1));
        assert!(!shape_analyze_tree_valid(shape, &format!("{shape}-1"), 4_999, 4_999, 1));
        assert!(!shape_analyze_tree_valid(shape, "other-root", 5_000, 5_000, 1));
    }
    assert!(!shape_analyze_tree_valid("other", "other-1", 5_000, 5_000, 1));
}

#[test]
fn shape_analyze_comparison_history_requires_original_checksums_and_preserves_each_v6_record() {
    let migrations = planning_migration_set().unwrap();
    let history: ShapeAnalyzeHistory = migrations.migrations().iter().map(|migration|
        (migration.version() as i32, migration.checksum().to_owned(), "fixed-synthetic-applied-at".to_owned())).collect();
    let v6 = history[..6].to_vec();
    assert!(shape_analyze_history_matches(&v6, &migrations, 6));
    assert!(shape_analyze_history_matches(&history, &migrations, 7));
    assert!(history.starts_with(&v6));
    assert!(!shape_analyze_history_matches(&v6, &migrations, 7));
    let mut changed = history.clone();
    changed[0].1 = "different-checksum".to_owned();
    assert!(!shape_analyze_history_matches(&changed, &migrations, 7));
    assert!(!changed.starts_with(&v6));
    changed = history.clone();
    changed[0].2 = "different-synthetic-applied-at".to_owned();
    assert!(shape_analyze_history_matches(&changed, &migrations, 7));
    assert!(!changed.starts_with(&v6), "even a valid checksum cannot disguise replacing an original registry record");
}
