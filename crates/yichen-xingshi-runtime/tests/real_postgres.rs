use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_jobs::job_migration_set;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION, XINGSHI_FORMAL_BINDING_PROFILE_ID,
    XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, beichen_governance_migration_set,
    xingshi_formal_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const WORKSPACE_ID: &str = "workspace-xingshi-real";

/// A fresh installation applies the formal base schema and current governance
/// migrations; receipt-only upgrades have their own isolated acceptance test.
#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn fresh_schema_installs_current_formal_and_governance_contracts() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-xingshi-fresh-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");

    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("9".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &job_migration_set().expect("job migrations"))
        .expect("apply job migrations");
    let migrations = xingshi_formal_migration_set().expect("xingshi migrations");
    assert_eq!(XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, 8);
    assert_eq!(migrations.migrations().len() as u32, XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION);
    catalog
        .apply_migrations(&target, &migrations)
        .expect("install fresh schema");
    catalog
        .apply_migrations(&target, &migrations)
        .expect("migration catalog idempotence");
    let governance = beichen_governance_migration_set().expect("governance migrations");
    assert_eq!(BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION, 3);
    assert_eq!(governance.migrations().len(), 3);
    catalog
        .apply_migrations(&target, &governance)
        .expect("install fresh governance schema");

    let mut inspect = catalog.connect(&target).expect("inspect");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_settings
             (workspace_id, enabled, timezone_name, binding_profile_id, revision,
              created_at_unix_ms, updated_at_unix_ms)
             VALUES ($1, true, 'Asia/Hong_Kong', $2, 1, 1, 1)",
            &[&WORKSPACE_ID, &XINGSHI_FORMAL_BINDING_PROFILE_ID],
        )
        .expect("current settings contract");

    let retired_tables = inspect
        .query(
            "SELECT table_name
             FROM information_schema.tables
             WHERE table_schema = 'yichen_xingshi'
               AND table_name = ANY($1::text[])
             ORDER BY table_name",
            &[&vec!["cognition_query_plans", "cognition_related_inputs"]],
        )
        .expect("inspect retired tables");
    assert!(retired_tables.is_empty());

    let retired_relationship_columns = inspect
        .query(
            "SELECT table_name, column_name
             FROM information_schema.columns
             WHERE table_schema = 'yichen_xingshi'
               AND table_name = ANY($1::text[])
               AND column_name = ANY($2::text[])
             ORDER BY table_name, column_name",
            &[
                &vec!["relationship_records", "relationship_account_bindings"],
                &vec![
                    "person_key",
                    "real_name",
                    "accounts_json",
                    "relation",
                    "affinity",
                    "impression",
                    "important_memories_json",
                    "recent_notes",
                    "memo",
                    "legacy_fields_json",
                ],
            ],
        )
        .expect("inspect retired relationship columns");
    assert!(retired_relationship_columns.is_empty());

    let formal_task_constraint: String = inspect
        .query_one(
            "SELECT pg_get_constraintdef(oid)
             FROM pg_constraint
             WHERE conrelid = 'yichen_xingshi.formal_runs'::regclass
               AND conname = 'formal_runs_task_kind_check'",
            &[],
        )
        .expect("formal task constraint")
        .get(0);
    assert!(formal_task_constraint.contains("weekly_journal"));
    assert!(!formal_task_constraint.contains("weekly_review"));

    drop(inspect);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}
