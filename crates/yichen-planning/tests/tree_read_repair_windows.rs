#![cfg(windows)]

use postgres::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};
use yichen_contracts::*;
use yichen_planning::{
    PlanningErrorKind, PlanningScope, PostgresPlanningService, planning_migration_set,
};
use yichen_postgres_runtime::{
    BootstrapCredential, ClusterInitOutcome, DatabaseProvisionOutcome, DatabaseTarget,
    MigrationApplyHook, MigrationDefinition, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, PostgresRuntimeError, PostgresRuntimeErrorKind, PostgresStartOutcome,
    PostgresStopOutcome, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

#[path = "support/planning_projection.rs"]
mod planning_projection;
#[path = "support/planning_shape_seed.rs"]
mod planning_shape_seed;
#[path = "support/planning_tree_revision.rs"]
mod planning_tree_revision;

const BASE: u64 = 1_790_841_600_000;
const LEGACY_V7_SHA256: &str = "46ea3cb5e91d2e22f997f407e23628e71dabd00c4530b851d618bac7f14c09bd";
const LEGACY_V7_SQL: &str = include_str!("../src/migrations/0007_task_projection.sql");
const EXECUTED_REVISION: &str = "0007_task_projection_indexed";
const SEED_SHA256: &str = "52dc9c907b2aad7d05ffd23c51eeebde298bced2474041d25388a652d5445502";
const COMPLETION_FAULT: &str = "SELECT nextval('yichen_planning.b4_completion_marker');
    DO $$ BEGIN RAISE EXCEPTION 'B4 owned completion fault'; END $$;";

fn hold(phase: &'static str, reason: &'static str) -> Value {
    json!({"phase":phase,"kind":"hold","reason":reason})
}
fn require(valid: bool, phase: &'static str, reason: &'static str) -> Result<(), Value> {
    if valid {
        Ok(())
    } else {
        Err(hold(phase, reason))
    }
}
fn runtime_error(phase: &'static str, error: &PostgresRuntimeError) -> Value {
    json!({"phase":phase,"kind":"postgres_runtime_error","runtime_kind":format!("{:?}",error.kind()),
        "sqlstate":null,"sqlstate_available":false})
}
fn db_error(phase: &'static str, error: &postgres::Error) -> Value {
    let database = error.as_db_error();
    let code = database.map(|error| error.code().code()).filter(|code| {
        code.len() == 5
            && code
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    });
    json!({"phase":phase,"kind":if database.is_some() {"postgres_sql_error"} else {"postgres_client_error"},
        "sqlstate":code,"sqlstate_available":code.is_some()})
}
fn digest(value: &impl serde::Serialize) -> Result<String, Value> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| hold("snapshot", "structured_synthetic_snapshot_encoding_failed"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<(), Value> {
    let io = |error: std::io::Error| json!({"phase":"owned_receipt","kind":"io_error","io_kind":format!("{:?}",error.kind())});
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    serde_json::to_writer_pretty(&mut file, value)
        .map_err(|_| hold("owned_receipt", "structured_encoding_failed"))?;
    file.flush().map_err(io)?;
    file.sync_all().map_err(io)
}
fn timeouts(client: &mut Client) -> Result<Vec<String>, Value> {
    let row = client
        .query_one(
            "SELECT current_setting('statement_timeout'),current_setting('lock_timeout'),
        current_setting('idle_in_transaction_session_timeout')",
            &[],
        )
        .map_err(|error| db_error("timeouts", &error))?;
    (0..3)
        .map(|index: usize| {
            row.try_get(index)
                .map_err(|error| db_error("timeouts", &error))
        })
        .collect()
}
type History = Vec<(i32, String, String)>;
fn history(client: &mut Client, set: &MigrationSet, count: usize) -> Result<History, Value> {
    let rows = client
        .query(
            "SELECT version,checksum::text,applied_at::text FROM yichen_runtime.schema_migrations
        WHERE module_name=$1 ORDER BY version",
            &[&set.module().as_str()],
        )
        .map_err(|error| db_error("history", &error))?;
    let observed = rows
        .iter()
        .map(|row| {
            Ok((
                row.try_get(0)
                    .map_err(|error| db_error("history", &error))?,
                row.try_get(1)
                    .map_err(|error| db_error("history", &error))?,
                row.try_get(2)
                    .map_err(|error| db_error("history", &error))?,
            ))
        })
        .collect::<Result<History, Value>>()?;
    require(
        observed.len() == count
            && observed
                .iter()
                .zip(set.migrations())
                .all(|((version, checksum, _), expected)| {
                    u32::try_from(*version).ok() == Some(expected.version())
                        && checksum == expected.checksum()
                }),
        "history",
        "exact_definition_version_checksum_history_required",
    )?;
    Ok(observed)
}
fn history_fields(value: &History) -> Value {
    json!(
        value
            .iter()
            .map(|(version, checksum, _)| json!({"version":version,"checksum":checksum}))
            .collect::<Vec<_>>()
    )
}
fn v7_absent(client: &mut Client) -> Result<bool, Value> {
    client
        .query_one(
            "SELECT to_regclass('yichen_planning.task_projection') IS NULL
        AND to_regclass('yichen_planning.task_projection_guard') IS NULL
        AND to_regclass('yichen_planning.planning_items_parent_sort') IS NULL
        AND to_regprocedure('yichen_planning.guard_task_projection()') IS NULL
        AND NOT EXISTS(SELECT 1 FROM pg_trigger WHERE tgrelid='yichen_planning.items'::regclass
            AND tgname='planning_task_projection_guard' AND NOT tgisinternal)",
            &[],
        )
        .map_err(|error| db_error("v7_objects", &error))?
        .try_get(0)
        .map_err(|error| db_error("v7_objects", &error))
}
fn business_snapshot(client: &mut Client) -> Result<Value, Value> {
    client.query_one("SELECT jsonb_build_object(
        'items',(SELECT jsonb_agg(to_jsonb(i) ORDER BY scope_id,item_id) FROM yichen_planning.items i),
        'scopes',(SELECT jsonb_agg(to_jsonb(s) ORDER BY scope_id) FROM yichen_planning.scope_state s),
        'clocks',(SELECT jsonb_agg(to_jsonb(c) ORDER BY scope_id,task_id) FROM yichen_planning.task_completion_state c),
        'receipts',(SELECT jsonb_agg(to_jsonb(o) ORDER BY scope_id,mutation_id) FROM yichen_planning.operations o))", &[])
        .map_err(|error| db_error("business_snapshot",&error))?.try_get(0).map_err(|error| db_error("business_snapshot",&error))
}
fn marker(client: &mut Client) -> Result<i64, Value> {
    client
        .query_one(
            "SELECT last_value FROM yichen_planning.b4_completion_marker",
            &[],
        )
        .map_err(|error| db_error("completion_marker", &error))?
        .try_get(0)
        .map_err(|error| db_error("completion_marker", &error))
}
fn fresh_v6<'a>(
    manager: &'a PostgresProcessManager,
    set: &MigrationSet,
    key_byte: &str,
) -> Result<
    (
        yichen_postgres_runtime::PostgresDatabaseCatalog<'a>,
        DatabaseTarget,
    ),
    Value,
> {
    let catalog = manager
        .database_catalog()
        .map_err(|error| runtime_error("catalog", &error))?;
    let key = WorkspaceDatabaseKey::new(key_byte.repeat(32))
        .map_err(|error| runtime_error("workspace_key", &error))?;
    require(
        catalog
            .ensure_workspace_database(&key)
            .map_err(|error| runtime_error("database_create", &error))?
            == DatabaseProvisionOutcome::Created,
        "database_create",
        "fresh_owned_database_required",
    )?;
    let target = DatabaseTarget::workspace(&key);
    let v6 = MigrationSet::new(set.module().clone(), set.migrations()[..6].to_vec())
        .map_err(|error| runtime_error("v6_set", &error))?;
    let applied = catalog
        .apply_migrations(&target, &v6)
        .map_err(|error| runtime_error("v6_setup", &error))?;
    require(
        applied.previous_version == 0
            && applied.current_version == 6
            && applied.applied_versions == [1, 2, 3, 4, 5, 6],
        "v6_setup",
        "original_six_migrations_required_on_fresh_database",
    )?;
    Ok((catalog, target))
}

fn run_owned(
    case: &'static str,
    fixture_name: &'static str,
    attempt: fn(&PostgresProcessManager, &MigrationSet, &Path, &mut Value) -> Result<(), Value>,
) {
    use std::os::windows::fs::MetadataExt;
    assert!(
        !cfg!(debug_assertions),
        "normal release planning harness only"
    );
    assert_eq!(
        std::env::var("YICHEN_PLANNING_TREE_REPAIR_APPROVED")
            .ok()
            .as_deref(),
        Some("fresh-owned-r10-indexed-v7")
    );
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let validation = workspace
        .join(".validation/r10-20261016")
        .canonicalize()
        .unwrap();
    let expected = validation.join(fixture_name);
    let supplied = PathBuf::from(
        std::env::var_os("YICHEN_PLANNING_TREE_REPAIR_ROOT").expect("exact fresh case root"),
    );
    assert_eq!(supplied.file_name(), expected.file_name());
    assert_eq!(
        supplied.parent().unwrap().canonicalize().unwrap(),
        validation
    );
    let receipt = PathBuf::from(
        std::env::var_os("YICHEN_PLANNING_TREE_REPAIR_RECEIPT_ROOT")
            .expect("fresh supervisor receipt"),
    )
    .canonicalize()
    .unwrap();
    assert_eq!(receipt.parent(), Some(validation.as_path()));
    let name = receipt.file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with(&format!("planning-tree-repair-{case}-"))
            && name.len() <= 100
            && name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    );
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("original A04 runtime"))
            .canonicalize()
            .unwrap();
    assert_eq!(
        runtime,
        workspace
            .join("build/yichen-r9-20261015-a04-native-assets/runtime/postgresql")
            .canonicalize()
            .unwrap()
    );
    for path in [
        validation.as_path(),
        receipt.as_path(),
        runtime.as_path(),
        supplied.parent().unwrap(),
    ] {
        for ancestor in path.ancestors() {
            assert_eq!(
                fs::symlink_metadata(ancestor).unwrap().file_attributes() & 0x400,
                0,
                "no reparse route"
            );
        }
    }
    let set = planning_migration_set().expect("compiled production migration set");
    assert_eq!(set.migrations().len(), 7);
    let legacy =
        MigrationDefinition::new(7, LEGACY_V7_SQL).expect("immutable complete legacy definition");
    assert_eq!(LEGACY_V7_SQL.len(), 8438);
    assert_eq!(legacy.checksum(), LEGACY_V7_SHA256);
    assert_eq!(set.compatible_applied_definitions(), [legacy]);
    assert_ne!(set.migrations()[6].checksum(), LEGACY_V7_SHA256);
    assert_eq!(planning_shape_seed::SHAPE_V6_SEED_SQL.len(), 975);
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(planning_shape_seed::SHAPE_V6_SEED_SQL.as_bytes())
        ),
        SEED_SHA256
    );
    let root = expected;
    fs::create_dir(&root).expect("fresh owned case only, never reuse or overwrite a prior attempt");
    assert_eq!(
        fs::symlink_metadata(&root).unwrap().file_attributes() & 0x400,
        0
    );
    let cluster = root.join("cluster");
    write_json(&root.join("repair-claimed.json"),&json!({"schema_version":1,"case":case,
        "original_test_pid":std::process::id(),"fixture_root":root,"cluster":cluster,"receipt_root":receipt,
        "runtime":runtime,"actual_execution_checksum":set.migrations()[6].checksum(),
        "accepted_legacy_checksum":LEGACY_V7_SHA256,"executed_revision":EXECUTED_REVISION,"old_fixture_access_or_copy":false,
        "fresh_only":true,"post_test_cleanup_performed":false})).expect("fresh fixed-field claim");
    let mut report = json!({"schema_version":1,"case":case,"synthetic_only":true,"fixture_root":root,"cluster":cluster,
        "runtime":runtime,"actual_execution_checksum":set.migrations()[6].checksum(),
        "accepted_legacy_checksum":LEGACY_V7_SHA256,"executed_revision":EXECUTED_REVISION,"original_seed_sha256":SEED_SHA256,
        "migration_definition_count":7,"old_fixture_access_or_copy":false,"direct_harness_analyze_calls":0,
        "statistics_rollback_claimed":false,"planner_knobs_changed":false,"timeouts_changed":false,
        "passed":false,"formal_stop_verified":false,"capture_complete":false,
        "normal_package_acceptance_claimed":false,"cluster_retained":true,"post_test_cleanup_performed":false});
    let credential =
        BootstrapCredential::from_secret("a".repeat(64)).expect("fixed synthetic credential");
    let initialized = PostgresClusterInitializer::new(&runtime, &cluster)
        .and_then(|initializer| initializer.initialize(&credential));
    match initialized {
        Ok(ClusterInitOutcome::Created) => {
            report["initialize"] = json!({"outcome":"created_fresh_cluster"})
        }
        outcome => {
            report["initialize"] = match outcome {
                Err(error) => runtime_error("initialize", &error),
                _ => hold("initialize", "existing_cluster_must_not_be_reused"),
            };
            write_json(&receipt.join("repair.json"), &report).expect("retained initialize failure");
            panic!("HOLD: fresh planning repair initialization did not create a new cluster");
        }
    }
    let mut manager = match PostgresProcessManager::new(&runtime, &cluster, credential) {
        Ok(manager) => manager,
        Err(error) => {
            report["manager"] = runtime_error("manager", &error);
            write_json(&receipt.join("repair.json"), &report).expect("retained manager failure");
            panic!("HOLD: fresh planning repair manager unavailable");
        }
    };
    let start = manager.start();
    let started = matches!(&start, Ok(PostgresStartOutcome::Started { .. }));
    report["owned_postmaster_pid"] = json!(manager.snapshot().operating_system_pid);
    match &start {
        Ok(PostgresStartOutcome::Started { .. }) => {
            report["start"] = json!({"outcome":"started_fresh_cluster"})
        }
        Ok(PostgresStartOutcome::AlreadyRunning { .. }) => {
            report["start"] = hold("start", "unexpected_unowned_running_postmaster_preserved");
            std::mem::forget(manager);
            write_json(&receipt.join("repair.json"), &report)
                .expect("retained unowned-process hold");
            panic!("HOLD: raced unowned postmaster preserved, no SQL or stop");
        }
        Err(error) => report["start"] = runtime_error("start", error),
    }
    let result = if started {
        // Existing compatibility helpers assert internally. Preserve their source
        // line on failure, but never print a DbError/panic payload or skip stop.
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|info| {
            eprintln!(
                "owned_planning_assertion_failed source_line={}",
                info.location().map_or(0, |location| location.line())
            )
        }));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            attempt(&manager, &set, &root, &mut report)
        }));
        std::panic::set_hook(previous_hook);
        match outcome {
            Ok(result) => result,
            Err(_) => Err(hold("owned_attempt", "assertion_failed_payload_redacted")),
        }
    } else {
        Err(hold("start", "new_owned_cluster_not_started"))
    };
    if let Err(error) = &result {
        report["failure"] = error.clone();
    }
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    report["formal_stop"] = match &stopped {
        Ok(PostgresStopOutcome::Stopped) => json!({"outcome":"stopped"}),
        Ok(PostgresStopOutcome::AlreadyStopped) => json!({"outcome":"already_stopped"}),
        Err(error) => runtime_error("formal_stop", error),
    };
    let formal_stop = started
        && matches!(&stopped, Ok(PostgresStopOutcome::Stopped))
        && !cluster.join("postmaster.pid").exists();
    if stopped.is_err() {
        std::mem::forget(manager);
    }
    report["formal_stop_verified"] = json!(formal_stop);
    report["postmaster_pid_file_absent"] = json!(!cluster.join("postmaster.pid").exists());
    report["capture_complete"] = json!(started && formal_stop);
    let passed = result.is_ok() && formal_stop;
    report["passed"] = json!(passed);
    write_json(&receipt.join("repair.json"), &report)
        .expect("retain bounded repair report after all clients and stop");
    assert!(
        passed,
        "retain the real planning repair failure; no replay, timeout increase, planner retry or cleanup"
    );
}

fn shape_facts(client: &mut Client) -> Result<Value, Value> {
    let row = client.query_one("WITH expected(scope_id,item_id,parent_task_id,title) AS (
        SELECT 'shape-deep','deep-'||n,CASE WHEN n=1 THEN NULL ELSE 'deep-'||(n-1) END,'synthetic deep' FROM generate_series(1,5000) n
        UNION ALL SELECT 'shape-star','star-'||n,CASE WHEN n=1 THEN NULL ELSE 'star-1' END,'synthetic star' FROM generate_series(1,5000) n)
        SELECT (SELECT count(*) FROM yichen_planning.items),
        (SELECT count(*) FROM expected e JOIN yichen_planning.items i USING(scope_id,item_id)
            WHERE i.parent_task_id IS NOT DISTINCT FROM e.parent_task_id AND i.title=e.title
                AND i.kind='task' AND i.notes='' AND i.body='' AND i.task_status='todo'
                AND i.created_at_unix_ms=1790841600000 AND i.updated_at_unix_ms=1790841600000
                AND i.revision=1 AND i.sort_value=9223372036854775807
                AND i.archived_at_unix_ms IS NULL AND i.completed_at_unix_ms IS NULL),
        (SELECT count(*) FROM yichen_planning.scope_state),
        (SELECT count(*) FROM yichen_planning.scope_state WHERE scope_id IN ('shape-deep','shape-star') AND change_cursor=0),
        (SELECT count(*) FROM yichen_planning.task_completion_state),
        (SELECT count(*) FROM yichen_planning.operations)", &[]).map_err(|error|db_error("shape_facts",&error))?;
    Ok(
        json!({"items":row.try_get::<_,i64>(0).map_err(|error|db_error("shape_facts",&error))?,
        "matching_original_seed_items":row.try_get::<_,i64>(1).map_err(|error|db_error("shape_facts",&error))?,
        "scopes":row.try_get::<_,i64>(2).map_err(|error|db_error("shape_facts",&error))?,
        "matching_original_scopes":row.try_get::<_,i64>(3).map_err(|error|db_error("shape_facts",&error))?,
        "clocks":row.try_get::<_,i64>(4).map_err(|error|db_error("shape_facts",&error))?,
        "receipts":row.try_get::<_,i64>(5).map_err(|error|db_error("shape_facts",&error))?}),
    )
}
fn original_shape_matches(facts: &Value, clocks: i64) -> bool {
    facts["items"] == 10_000
        && facts["matching_original_seed_items"] == 10_000
        && facts["scopes"] == 2
        && facts["matching_original_scopes"] == 2
        && facts["clocks"] == clocks
        && facts["receipts"] == 0
}
fn projection_facts(client: &mut Client) -> Result<Value, Value> {
    let row = client.query_one("SELECT count(*),count(*) FILTER(WHERE p.scope_id='shape-deep'),count(*) FILTER(WHERE p.scope_id='shape-star'),
        COALESCE(bool_and(p.child_count=CASE WHEN p.scope_id='shape-deep' THEN CASE WHEN p.task_id='deep-5000' THEN 0 ELSE 1 END
                WHEN p.scope_id='shape-star' THEN CASE WHEN p.task_id='star-1' THEN 4999 ELSE 0 END ELSE -1 END
            AND p.child_total_leaf_tasks=CASE WHEN p.scope_id='shape-deep' THEN CASE WHEN p.task_id='deep-5000' THEN 0 ELSE 1 END
                WHEN p.scope_id='shape-star' THEN CASE WHEN p.task_id='star-1' THEN 4999 ELSE 0 END ELSE -1 END
            AND p.child_completed_leaf_tasks=0 AND p.completed_leaf_tasks=0
            AND p.total_leaf_tasks=CASE WHEN p.scope_id='shape-deep' THEN 1
                WHEN p.scope_id='shape-star' THEN CASE WHEN p.task_id='star-1' THEN 4999 ELSE 1 END ELSE -1 END
            AND NOT p.effectively_archived AND p.fallback_completed_at_unix_ms IS NULL),false),
        NOT EXISTS(SELECT 1 FROM yichen_planning.items i LEFT JOIN yichen_planning.task_projection q
            ON q.scope_id=i.scope_id AND q.task_id=i.item_id WHERE i.kind='task' AND q.task_id IS NULL),
        (SELECT count(*) FROM yichen_planning.task_completion_state WHERE fingerprint='projection-v7' AND completed_since_unix_ms IS NULL)
        FROM yichen_planning.task_projection p", &[]).map_err(|error|db_error("projection_facts",&error))?;
    let rows: i64 = row
        .try_get(0)
        .map_err(|error| db_error("projection_facts", &error))?;
    let deep: i64 = row
        .try_get(1)
        .map_err(|error| db_error("projection_facts", &error))?;
    let star: i64 = row
        .try_get(2)
        .map_err(|error| db_error("projection_facts", &error))?;
    let values: bool = row
        .try_get(3)
        .map_err(|error| db_error("projection_facts", &error))?;
    let keys: bool = row
        .try_get(4)
        .map_err(|error| db_error("projection_facts", &error))?;
    let clocks: i64 = row
        .try_get(5)
        .map_err(|error| db_error("projection_facts", &error))?;
    Ok(
        json!({"rows":rows,"deep_rows":deep,"star_rows":star,"all_progress_matches":values,
        "all_source_keys_present":keys,"new_projection_v7_null_clocks":clocks,
        "passed":rows==10_000 && deep==5_000 && star==5_000 && values && keys && clocks==10_000}),
    )
}
fn shape_tree_valid(
    tree: &PlanningTaskTreeGetResult,
    shape: &str,
    database_ids: &[String],
) -> bool {
    let expected: std::collections::BTreeMap<_, _> = (1..=5000)
        .map(|index| {
            (
                format!("{shape}-{index}"),
                (index > 1).then(|| {
                    if shape == "deep" {
                        format!("deep-{}", index - 1)
                    } else {
                        "star-1".into()
                    }
                }),
            )
        })
        .collect();
    let ids: BTreeSet<_> = tree.items.iter().map(|item| &item.item_id).collect();
    let mut order = if shape == "deep" {
        (1..=5000)
            .map(|index| format!("deep-{index}"))
            .collect::<Vec<_>>()
    } else {
        database_ids
            .iter()
            .filter(|id| id.as_str() != "star-1")
            .cloned()
            .collect()
    };
    if shape == "star" {
        order.insert(0, "star-1".into());
    }
    tree.root_task_id == format!("{shape}-1")
        && tree.change_cursor == 0
        && tree.items.len() == 5000
        && ids.len() == 5000
        && tree.task_progress.len() == 5000
        && tree.items.iter().map(|item| &item.item_id).eq(order.iter())
        && tree.items.iter().all(|item| {
            expected.get(&item.item_id) == Some(&item.parent_task_id)
                && item.kind == PlanningItemKind::Task
                && item.title == format!("synthetic {shape}")
                && item.body.is_empty()
                && item.notes.is_empty()
                && item.schedule.is_none()
                && item.task_date.is_none()
                && item.task_status == Some(PlanningTaskStatus::Todo)
                && !item.effectively_archived
                && item.archived_at_unix_ms.is_none()
                && item.completed_at_unix_ms.is_none()
                && item.created_at_unix_ms == BASE
                && item.updated_at_unix_ms == BASE
                && item.revision == 1
                && item.task_has_children
                    == (if shape == "deep" {
                        item.item_id != "deep-5000"
                    } else {
                        item.item_id == "star-1"
                    })
        })
        && tree
            .task_progress
            .iter()
            .zip(&tree.items)
            .all(|(progress, item)| {
                progress.task_id == item.item_id
                    && progress.completed_leaf_tasks == 0
                    && progress.total_leaf_tasks
                        == if shape == "star" && item.item_id == "star-1" {
                            4999
                        } else {
                            1
                        }
            })
}
fn shape_attempt(
    manager: &PostgresProcessManager,
    set: &MigrationSet,
    root: &Path,
    report: &mut Value,
) -> Result<(), Value> {
    report["v6_setup_apply_call_count"] = json!(1);
    report["standard_full_apply_call_count"] = json!(0);
    report["original_tree_read_call_count"] = json!(0);
    report["tree_reads"] = json!([{"shape":"star","outcome":"not_attempted"},{"shape":"deep","outcome":"not_attempted"}]);
    let (catalog, target) = fresh_v6(manager, set, "d")?;
    let mut client = catalog
        .connect(&target)
        .map_err(|error| runtime_error("shape_connect", &error))?;
    let ordinary = timeouts(&mut client)?;
    report["ordinary_timeouts"] = json!(&ordinary);
    require(
        ordinary == ["5s", "2s", "10s"],
        "shape_timeouts",
        "original_connection_contract_required",
    )?;
    client
        .batch_execute(planning_shape_seed::SHAPE_V6_SEED_SQL)
        .map_err(|error| db_error("original_shape_seed", &error))?;
    report["original_seed_batch_call_count"] = json!(1);
    let before = shape_facts(&mut client)?;
    report["before"] = before.clone();
    require(
        original_shape_matches(&before, 0),
        "shape_before",
        "exact_original_seed_and_empty_clocks_receipts_required",
    )?;
    let original_history = history(&mut client, set, 6)?;
    report["original_v6_records"] = history_fields(&original_history);
    require(
        v7_absent(&mut client)?,
        "shape_before",
        "fresh_unregistered_v7_objects_required",
    )?;
    drop(client);
    report["standard_full_apply_call_count"] = json!(1);
    let started = Instant::now();
    let applied = catalog.apply_migrations(&target, set);
    report["standard_full_apply_elapsed_ms"] = json!(started.elapsed().as_millis());
    let applied =
        applied.map_err(|error| runtime_error("shape_standard_production_apply", &error))?;
    report["standard_full_apply"] = json!({"previous_version":applied.previous_version,"current_version":applied.current_version,
        "applied_versions":applied.applied_versions});
    require(
        applied.previous_version == 6
            && applied.current_version == 7
            && applied.applied_versions == [7],
        "shape_standard_production_apply",
        "only_real_indexed_pending_v7_must_commit",
    )?;
    let mut client = catalog
        .connect(&target)
        .map_err(|error| runtime_error("shape_verify_connect", &error))?;
    let final_history = history(&mut client, set, 7)?;
    let records_unchanged = final_history.starts_with(&original_history);
    report["registered_migrations"] = history_fields(&final_history);
    report["original_v6_records_unchanged"] = json!(records_unchanged);
    let after = shape_facts(&mut client)?;
    report["after"] = after.clone();
    let projection = projection_facts(&mut client)?;
    let projection_passed = projection["passed"] == true;
    report["projection"] = projection;
    report["original_clock_preservation_scope"] =
        json!("empty_v6_clock_set_only_nonempty_compatibility_is_separate_contracts_gate");
    report["original_receipts_preserved"] =
        json!(before["receipts"] == 0 && after["receipts"] == 0);
    let helpers_absent = planning_tree_revision::helpers_absent(&mut client)?;
    report["temporary_helpers_absent"] = json!(helpers_absent);
    let migration_passed = records_unchanged
        && original_shape_matches(&after, 10_000)
        && projection_passed
        && helpers_absent;
    report["migration_acceptance_passed"] = json!(migration_passed);
    require(
        migration_passed,
        "shape_migration_verification",
        "original_history_seed_projection_clocks_or_receipts_mismatch",
    )?;
    let mut database_order = Vec::new();
    for shape in ["star", "deep"] {
        database_order.push(client.query("SELECT item_id FROM yichen_planning.items WHERE scope_id=$1 AND kind='task' ORDER BY item_id",
            &[&format!("shape-{shape}")]).map_err(|error|db_error("shape_database_id_order",&error))?.iter()
            .map(|row|row.try_get(0).map_err(|error|db_error("shape_database_id_order",&error))).collect::<Result<Vec<String>,Value>>()?);
    }
    let read_timeouts = timeouts(&mut client)?;
    report["tree_read_timeouts"] = json!(&read_timeouts);
    require(
        read_timeouts == ordinary,
        "shape_read_timeouts",
        "original_five_second_read_settings_required",
    )?;
    let service = PostgresPlanningService::new(client);
    let mut passed = true;
    for (index, shape) in ["star", "deep"].into_iter().enumerate() {
        let scope = PlanningScope::new(format!("shape-{shape}"))
            .map_err(|_| hold("shape_scope", "fixed_scope_invalid"))?;
        report["original_tree_read_call_count"] = json!(index + 1);
        let started = Instant::now();
        let result = service.task_tree_get(
            &scope,
            PlanningTaskTreeGetRequest {
                task_id: format!("{shape}-5000"),
            },
        );
        let elapsed = started.elapsed().as_millis();
        report["tree_reads"][index] = match result {
            Ok(tree) => {
                let full = shape_tree_valid(&tree, shape, &database_order[index]);
                let saved = write_json(&root.join(format!("{shape}-tree.json")), &tree);
                let stored = saved.is_ok();
                let valid = full && stored && elapsed < 5000;
                passed &= valid;
                json!({"shape":shape,"requested_leaf":format!("{shape}-5000"),"outcome":"returned","milliseconds":elapsed,
                    "items":tree.items.len(),"unique_ids":tree.items.iter().map(|item|&item.item_id).collect::<BTreeSet<_>>().len(),
                    "root":tree.root_task_id,"full_fields_parent_dfs_and_progress_order_valid":full,
                    "within_original_five_seconds":elapsed<5000,"receipt_stored":stored,"receipt_error":saved.err(),"passed":valid})
            }
            Err(error) => {
                passed = false;
                json!({"shape":shape,"requested_leaf":format!("{shape}-5000"),"outcome":"failed","milliseconds":elapsed,
                    "error_kind":format!("{:?}",error.kind()),"sqlstate":null,"sqlstate_available":false,"passed":false})
            }
        };
    }
    drop(service);
    report["tree_read_acceptance_passed"] = json!(passed);
    require(
        passed,
        "shape_tree_reads",
        "both_original_full_tree_reads_must_succeed_within_original_budget",
    )
}

#[test]
#[ignore = "one fresh a02 original deep5000/star5000 seed; actual indexed-v7 definition and original 5s full-tree reads; no ANALYZE or old fixture replay"]
fn production_indexed_v7_and_bounded_tree_reads_accept_fresh_deep_and_star() {
    run_owned(
        "shapes",
        "planning-tree-repair-shapes-owned-a02",
        shape_attempt,
    );
}

fn planning_error(phase: &'static str, error: &yichen_planning::PlanningError) -> Value {
    json!({"phase":phase,"kind":"planning_error","planning_kind":format!("{:?}",error.kind()),
        "field":error.field(),"sqlstate":null,"sqlstate_available":false})
}
fn precondition(item: &PlanningItem) -> RevisionedWritePrecondition {
    RevisionedWritePrecondition {
        target_type: "planning.item".into(),
        target_id: item.item_id.clone(),
        expected_revision: item.revision,
    }
}
fn service_contracts(
    service: &PostgresPlanningService,
    probe: &mut Client,
    report: &mut Value,
) -> Result<(), Value> {
    let scope = PlanningScope::new("b4-owned-service-contracts")
        .map_err(|error| planning_error("service_scope", &error))?;
    let root = service
        .create_task(
            &scope,
            BASE,
            PlanningTaskCreateRequest {
                mutation_id: "b4-root".into(),
                title: "owned root".into(),
                body: "full root body\n".repeat(100),
                notes: "full root notes\n".repeat(100),
                parent_task_id: None,
                task_date: None,
            },
        )
        .map_err(|error| planning_error("service_create_root", &error))?
        .receipt
        .item;
    let child = service
        .create_task(
            &scope,
            BASE + 1,
            PlanningTaskCreateRequest {
                mutation_id: "b4-child".into(),
                title: "owned child".into(),
                body: "full child body\n".repeat(100),
                notes: "full child notes\n".repeat(100),
                parent_task_id: Some(root.item_id.clone()),
                task_date: None,
            },
        )
        .map_err(|error| planning_error("service_create_child", &error))?
        .receipt
        .item;
    let tree = service
        .task_tree_get(
            &scope,
            PlanningTaskTreeGetRequest {
                task_id: child.item_id.clone(),
            },
        )
        .map_err(|error| planning_error("service_full_tree", &error))?;
    let full_fields = tree.root_task_id == root.item_id
        && tree.items.len() == 2
        && tree.task_progress.len() == 2
        && tree.items[0].item_id == root.item_id
        && tree.items[1].item_id == child.item_id
        && tree.items[0].body == root.body
        && tree.items[0].notes == root.notes
        && tree.items[1].body == child.body
        && tree.items[1].notes == child.notes
        && tree.items[0].task_has_children
        && !tree.items[1].task_has_children
        && tree
            .items
            .iter()
            .zip(&tree.task_progress)
            .all(|(item, progress)| item.item_id == progress.task_id);
    report["full_fields_and_progress_order_passed"] = json!(full_fields);
    require(
        full_fields,
        "service_full_tree",
        "full_fields_parent_first_order_and_progress_alignment_required",
    )?;
    let current = service
        .get(
            &scope,
            PlanningItemGetRequest {
                item_id: root.item_id.clone(),
            },
        )
        .map_err(|error| planning_error("service_get_root", &error))?
        .item;
    let cycle = service.update_task(
        &scope,
        BASE + 2,
        PlanningTaskUpdateRequest {
            mutation_id: "b4-cycle-refused".into(),
            precondition: precondition(&current),
            title: current.title.clone(),
            body: current.body.clone(),
            notes: current.notes.clone(),
            parent_task_id: Some(child.item_id.clone()),
            task_date: None,
        },
    );
    let cycle_refused = matches!(&cycle,Err(error) if error.kind()==PlanningErrorKind::InvalidRequest && error.field()==Some("parent_task_id"));
    report["supported_writer_cycle_refused"] = json!(cycle_refused);
    require(
        cycle_refused,
        "service_cycle",
        "supported_writer_must_reject_cycle_with_original_error",
    )?;
    let trigger = probe.execute(
        "UPDATE yichen_planning.items SET parent_task_id=$3 WHERE scope_id=$1 AND item_id=$2",
        &[&scope.workspace_id(), &root.item_id, &child.item_id],
    );
    let trigger_refused = matches!(&trigger,Err(error) if error.as_db_error().is_some_and(|database|
        database.code().code()=="P0001" && database.message()=="Planning task cycle or excessive depth"));
    report["unchanged_database_trigger_cycle_refused"] = json!(trigger_refused);
    require(
        trigger_refused,
        "service_cycle_trigger",
        "original_trigger_must_reject_cycle_not_timeout_or_transport",
    )?;
    service
        .complete_task(
            &scope,
            BASE + 3,
            PlanningTaskCompleteRequest {
                mutation_id: "b4-complete-child".into(),
                precondition: precondition(&child),
                completed: true,
            },
        )
        .map_err(|error| planning_error("service_complete", &error))?;
    let completed = service
        .get(
            &scope,
            PlanningItemGetRequest {
                item_id: root.item_id.clone(),
            },
        )
        .map_err(|error| planning_error("service_completed_root", &error))?;
    let completion = completed.item.task_status == Some(PlanningTaskStatus::Completed)
        && completed
            .task_progress
            .as_ref()
            .is_some_and(|value| value.total_leaf_tasks == 1 && value.completed_leaf_tasks == 1);
    report["completion_progress_passed"] = json!(completion);
    require(
        completion,
        "service_completion",
        "unchanged_projection_completion_semantics_required",
    )?;
    let archived = service
        .archive(
            &scope,
            BASE + 4,
            PlanningArchiveRequest {
                mutation_id: "b4-archive-root".into(),
                precondition: precondition(&completed.item),
            },
        )
        .map_err(|error| planning_error("service_archive", &error))?
        .receipt
        .item;
    let archived_tree = service
        .task_tree_get(
            &scope,
            PlanningTaskTreeGetRequest {
                task_id: child.item_id.clone(),
            },
        )
        .map_err(|error| planning_error("service_archived_tree", &error))?;
    let archive_preserved = archived_tree.items.len() == 2
        && archived_tree
            .items
            .iter()
            .all(|item| item.effectively_archived)
        && archived_tree.items[0].body == root.body
        && archived_tree.items[1].body == child.body;
    report["archived_descendants_and_full_fields_preserved"] = json!(archive_preserved);
    require(
        archive_preserved,
        "service_archived_tree",
        "archived_full_tree_must_not_be_filtered_or_truncated",
    )?;
    service
        .restore(
            &scope,
            BASE + 5,
            PlanningRestoreRequest {
                mutation_id: "b4-restore-root".into(),
                precondition: precondition(&archived),
            },
        )
        .map_err(|error| planning_error("service_restore", &error))?;
    let other = PlanningScope::new("b4-owned-other-scope")
        .map_err(|error| planning_error("service_other_scope", &error))?;
    let scoped = service.task_tree_get(
        &other,
        PlanningTaskTreeGetRequest {
            task_id: child.item_id.clone(),
        },
    );
    let scope_refused = matches!(&scoped,Err(error) if error.kind()==PlanningErrorKind::NotFound);
    report["foreign_scope_request_not_found"] = json!(scope_refused);
    require(
        scope_refused,
        "service_scope",
        "scope_predicates_must_not_return_a_foreign_tree",
    )?;
    probe.execute("UPDATE yichen_planning.items SET title='owned unsupported SQL mutation' WHERE scope_id=$1 AND item_id=$2",
        &[&scope.workspace_id(),&child.item_id]).map_err(|error|db_error("dirty_fixture",&error))?;
    let dirty = service.task_tree_get(
        &scope,
        PlanningTaskTreeGetRequest {
            task_id: root.item_id.clone(),
        },
    );
    let dirty_refused =
        matches!(&dirty,Err(error) if error.kind()==PlanningErrorKind::StorageIntegrity);
    report["dirty_fence_refused_without_clearing"] = json!(dirty_refused);
    require(
        dirty_refused,
        "service_dirty_fence",
        "unsupported_mutation_must_still_fail_closed",
    )
}

fn contracts_attempt(
    manager: &PostgresProcessManager,
    set: &MigrationSet,
    _root: &Path,
    report: &mut Value,
) -> Result<(), Value> {
    report["v6_setup_apply_call_count"] = json!(1);
    let (catalog, target) = fresh_v6(manager, set, "d")?;
    let mut probe = catalog
        .connect(&target)
        .map_err(|error| runtime_error("contracts_connect", &error))?;
    let ordinary = timeouts(&mut probe)?;
    report["ordinary_timeouts"] = json!(&ordinary);
    require(
        ordinary == ["5s", "2s", "10s"],
        "contracts_timeouts",
        "original_connection_contract_required",
    )?;
    let legacy = planning_projection::seed_v6_fixture(&mut probe);
    planning_tree_revision::seed_rollup_cases(&mut probe)?;
    let original_history = history(&mut probe, set, 6)?;
    let original_business = business_snapshot(&mut probe)?;
    report["original_v6_records"] = history_fields(&original_history);
    report["original_business_sha256"] = json!(digest(&original_business)?);
    let counts = probe
        .query_one(
            "SELECT (SELECT count(*) FROM yichen_planning.task_completion_state),
        (SELECT count(*) FROM yichen_planning.operations)",
            &[],
        )
        .map_err(|error| db_error("legacy_counts", &error))?;
    let clock_count: i64 = counts
        .try_get(0)
        .map_err(|error| db_error("legacy_counts", &error))?;
    let receipt_count: i64 = counts
        .try_get(1)
        .map_err(|error| db_error("legacy_counts", &error))?;
    report["nonempty_v6_clock_rows"] = json!(clock_count);
    report["nonempty_v6_receipt_rows"] = json!(receipt_count);
    require(
        clock_count == 4 && receipt_count == 1,
        "legacy_counts",
        "existing_nonempty_compatibility_fixture_required",
    )?;
    probe
        .batch_execute(
            "CREATE SEQUENCE yichen_planning.b4_completion_marker START 1;
        SELECT nextval('yichen_planning.b4_completion_marker');",
        )
        .map_err(|error| db_error("marker_setup", &error))?;
    let before_marker = marker(&mut probe)?;
    let fault = set
        .clone()
        .with_apply_hooks(vec![
            MigrationApplyHook::new(7, "SELECT 1;")
                .and_then(|hook| hook.with_completion_sql(COMPLETION_FAULT))
                .map_err(|error| runtime_error("fault_hook", &error))?,
        ])
        .map_err(|error| runtime_error("fault_set", &error))?;
    report["pending_status_call_count"] = json!(1);
    let pending = catalog
        .migration_status(&target, &fault)
        .map_err(|error| runtime_error("pending_status", &error))?;
    let status_marker = marker(&mut probe)?;
    let pending_status_read_only = pending.current_version == 6
        && pending.target_version == 7
        && pending.pending_versions == [7]
        && status_marker == before_marker;
    report["pending_status_read_only"] = json!(pending_status_read_only);
    require(
        pending_status_read_only,
        "pending_status",
        "status_must_not_execute_pending_preparation_or_completion",
    )?;
    report["fault_pending_full_apply_call_count"] = json!(1);
    let failed = catalog.apply_migrations(&target, &fault);
    report["fault_pending_full_apply"] = match &failed {
        Ok(value) => json!({"outcome":"unexpected_success","version":value.current_version}),
        Err(error) => runtime_error("fault_pending_full_apply", error),
    };
    let expected_failure = matches!(&failed,Err(error) if error.kind()==PostgresRuntimeErrorKind::MigrationApplyFailed);
    let after_marker = marker(&mut probe)?;
    report["completion_marker"] = json!({"before":before_marker,"after_fault":after_marker,
        "intentional_nontransactional_test_sequence":true,"business_or_statistics_rollback_proof":false});
    let rolled_history = history(&mut probe, set, 6)?;
    let rolled_business = business_snapshot(&mut probe)?;
    let schema_absent = v7_absent(&mut probe)?;
    let helpers_absent = planning_tree_revision::helpers_absent(&mut probe)?;
    let rollback = expected_failure
        && before_marker == 1
        && after_marker == 2
        && original_history == rolled_history
        && original_business == rolled_business
        && schema_absent
        && helpers_absent;
    report["completion_reached_proven_by_sequence"] =
        json!(before_marker == 1 && after_marker == 2);
    report["failed_apply_original_v6_records_unchanged"] =
        json!(original_history == rolled_history);
    report["failed_apply_business_sha256"] = json!(digest(&rolled_business)?);
    report["failed_apply_v7_schema_absent"] = json!(schema_absent);
    report["failed_apply_temporary_helpers_absent"] = json!(helpers_absent);
    report["full_indexed_sql_then_completion_fault_rollback_passed"] = json!(rollback);
    require(
        rollback,
        "completion_fault_rollback",
        "full_indexed_sql_completion_marker_and_schema_history_business_rollback_required",
    )?;
    let current_floor = planning_tree_revision::clock_floor(&mut probe)?;
    report["production_pending_full_apply_call_count"] = json!(1);
    let applied = catalog
        .apply_migrations(&target, set)
        .map_err(|error| runtime_error("contracts_production_apply", &error))?;
    require(
        applied.previous_version == 6
            && applied.current_version == 7
            && applied.applied_versions == [7],
        "contracts_production_apply",
        "only_real_indexed_pending_v7_must_commit",
    )?;
    let registered = history(&mut probe, set, 7)?;
    report["registered_migrations"] = history_fields(&registered);
    require(
        registered.starts_with(&original_history),
        "contracts_history",
        "original_v6_records_must_not_be_replaced",
    )?;
    let service = PostgresPlanningService::new(
        catalog
            .connect(&target)
            .map_err(|error| runtime_error("legacy_service_connect", &error))?,
    );
    planning_projection::assert_v6_fixture(&service, &mut probe, &legacy);
    report["nonempty_v6_clocks_receipt_replay_and_conservative_backfill_passed"] = json!(true);
    planning_tree_revision::reference_and_history_contracts(
        manager,
        set,
        &fault,
        &mut probe,
        &original_business,
        current_floor,
        report,
    )?;
    let legacy_tree = service
        .task_tree_get(
            &PlanningScope::new("projection-v6")
                .map_err(|error| planning_error("legacy_scope", &error))?,
            PlanningTaskTreeGetRequest {
                task_id: "v6-hidden".into(),
            },
        )
        .map_err(|error| planning_error("legacy_full_tree", &error))?;
    let legacy_full = legacy_tree.root_task_id == "v6-root"
        && legacy_tree
            .items
            .iter()
            .map(|item| item.item_id.as_str())
            .collect::<Vec<_>>()
            == ["v6-root", "v6-archived", "v6-hidden", "v6-leaf"]
        && legacy_tree.task_progress.len() == 4
        && legacy_tree
            .items
            .iter()
            .zip(&legacy_tree.task_progress)
            .all(|(item, progress)| item.item_id == progress.task_id);
    report["legacy_archived_full_tree_and_progress_order_passed"] = json!(legacy_full);
    require(
        legacy_full,
        "legacy_full_tree",
        "archived_descendants_and_database_lexical_preorder_required",
    )?;
    let no_op_before = business_snapshot(&mut probe)?;
    let no_op_history = history(&mut probe, set, 7)?;
    let no_op_marker = marker(&mut probe)?;
    report["already_v7_full_apply_call_count"] = json!(1);
    let already = catalog
        .apply_migrations(&target, &fault)
        .map_err(|error| runtime_error("already_v7_apply", &error))?;
    report["already_v7_status_call_count"] = json!(1);
    let status = catalog
        .migration_status(&target, &fault)
        .map_err(|error| runtime_error("already_v7_status", &error))?;
    let no_op_after = business_snapshot(&mut probe)?;
    let no_op_after_history = history(&mut probe, set, 7)?;
    let no_op_after_marker = marker(&mut probe)?;
    let skip = already.previous_version == 7
        && already.current_version == 7
        && already.applied_versions.is_empty()
        && status.current_version == 7
        && status.target_version == 7
        && status.pending_versions.is_empty()
        && no_op_before == no_op_after
        && no_op_history == no_op_after_history
        && no_op_marker == 2
        && no_op_after_marker == 2;
    report["already_v7_fault_hook_apply_and_status_skip_passed"] = json!(skip);
    report["already_v7_marker_before"] = json!(no_op_marker);
    report["already_v7_marker_after"] = json!(no_op_after_marker);
    require(
        skip,
        "already_v7_skip",
        "completed_migrations_must_not_execute_hook_or_change_history_business",
    )?;
    service_contracts(&service, &mut probe, report)?;
    drop(service);
    drop(probe);

    report["v6_setup_apply_call_count"] = json!(6);
    let (invalid_catalog, invalid_target) = fresh_v6(manager, set, "e")?;
    let mut invalid = invalid_catalog
        .connect(&invalid_target)
        .map_err(|error| runtime_error("invalid_forest_connect", &error))?;
    invalid.batch_execute("INSERT INTO yichen_planning.scope_state VALUES('b4-owned-invalid-forest',0);
        INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
            created_at_unix_ms,updated_at_unix_ms,revision,sort_value) VALUES
        ('b4-owned-invalid-forest','cycle-a','task','owned cycle a','','todo',NULL,1790841600000,1790841600000,1,9223372036854775807),
        ('b4-owned-invalid-forest','cycle-b','task','owned cycle b','','todo','cycle-a',1790841600000,1790841600000,1,9223372036854775807);
        UPDATE yichen_planning.items SET parent_task_id='cycle-b'
            WHERE scope_id='b4-owned-invalid-forest' AND item_id='cycle-a'")
        .map_err(|error|db_error("invalid_v6_forest_seed",&error))?;
    let invalid_before = business_snapshot(&mut invalid)?;
    let invalid_history = history(&mut invalid, set, 6)?;
    report["invalid_forest_full_apply_call_count"] = json!(1);
    let invalid_result = invalid_catalog.apply_migrations(&invalid_target, set);
    report["invalid_forest_error"] = match &invalid_result {
        Err(error) => runtime_error("invalid_forest_apply", error),
        Ok(value) => json!({"outcome":"unexpected_success","version":value.current_version}),
    };
    let invalid_after = business_snapshot(&mut invalid)?;
    let invalid_history_after = history(&mut invalid, set, 6)?;
    let invalid_refused = matches!(&invalid_result,Err(error) if error.kind()==PostgresRuntimeErrorKind::MigrationApplyFailed)
        && invalid_before == invalid_after
        && invalid_history == invalid_history_after
        && v7_absent(&mut invalid)?;
    report["invalid_forest_standard_apply_refused_and_rolled_back"] = json!(invalid_refused);
    report["invalid_forest_failure_phase_exposed_by_public_catalog"] = json!(false);
    require(
        invalid_refused,
        "invalid_forest",
        "original_invalid_forest_must_not_be_migrated_or_repaired_silently",
    )?;
    require(
        timeouts(&mut invalid)? == ordinary,
        "contracts_final_timeouts",
        "original_connection_contract_must_remain_unchanged",
    )?;
    drop(invalid);
    report["contracts_acceptance_passed"] = json!(true);
    Ok(())
}

#[test]
#[ignore = "one fresh a02 owned cluster; genuine original/current v7 reference, strict history, nonempty clocks/receipt, full-body rollback and unchanged writer/fence/forest contracts"]
fn production_indexed_v7_preserves_legacy_semantics_and_explicit_history_compatibility() {
    run_owned(
        "contracts",
        "planning-tree-repair-contracts-owned-a02",
        contracts_attempt,
    );
}
