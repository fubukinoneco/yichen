use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_jobs::job_migration_set;
use yichen_journal::journal_migration_set;
use yichen_mod_store::mod_store_migration_set;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_resource::external_collection::external_collection_migration_set;
use yichen_resource::resource_migration_set;
use yichen_runtime::StopReason;
use yichen_server::server_migration_set;
use yichen_transfer::transfer_migration_set;
use yichen_xingshi_bridge::{xingshi_knowledge_migration_set, xingshi_resource_migration_set};
use yichen_xingshi_runtime::{
    XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, xingshi_formal_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../var/test/postgresql-fresh-schema")
            .join(format!(
                "{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).expect("create fresh schema test root");
        Self(
            root.canonicalize()
                .expect("canonical fresh schema test root"),
        )
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove fresh schema test root");
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn initializes_every_current_schema_from_a_clean_database() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("runtime environment variable must be configured"),
    )
    .canonicalize()
    .expect("canonical PostgreSQL runtime");
    let fixture = TestRoot::new();
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
    let cluster = fixture.0.join("cluster");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("cluster initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, &cluster, credential).expect("process manager");
    manager.start().expect("start PostgreSQL");

    {
        let catalog = manager.database_catalog().expect("database catalog");
        let workspace_key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("workspace key");
        let target = DatabaseTarget::workspace(&workspace_key);
        catalog
            .ensure_workspace_database(&workspace_key)
            .expect("create clean workspace database");

        for set in migration_sets() {
            let target_version = set
                .migrations()
                .last()
                .expect("migration set must not be empty")
                .version();
            let before = catalog
                .migration_status(&target, &set)
                .expect("read clean migration status");
            assert_eq!(before.current_version, 0);
            assert_eq!(before.target_version, target_version);

            let report = catalog
                .apply_migrations(&target, &set)
                .unwrap_or_else(|error| {
                    panic!(
                        "create current schema {} from a clean database: {error:?}",
                        set.module().as_str()
                    )
                });
            assert_eq!(report.previous_version, 0);
            assert_eq!(report.current_version, target_version);

            let after = catalog
                .migration_status(&target, &set)
                .expect("read initialized migration status");
            assert_eq!(after.current_version, target_version);
            assert!(after.pending_versions.is_empty());
            assert!(
                catalog
                    .apply_migrations(&target, &set)
                    .expect("current migration set is already complete")
                    .applied_versions
                    .is_empty()
            );
        }

        assert_eq!(XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, 1);
        let mut client = catalog.connect(&target).expect("connect current schema");
        let retired_table_count = client
            .query_one(
                "SELECT count(*) FROM information_schema.tables
                 WHERE table_schema = 'yichen_xingshi'
                   AND table_name IN ('cognition_query_plans', 'cognition_related_inputs')",
                &[],
            )
            .expect("inspect retired tables")
            .get::<_, i64>(0);
        assert_eq!(retired_table_count, 0);

        let retired_relationship_column_count = client
            .query_one(
                "SELECT count(*) FROM information_schema.columns
                 WHERE table_schema = 'yichen_xingshi'
                   AND table_name = 'relationship_records'
                   AND column_name IN (
                       'person_key', 'real_name', 'accounts_json', 'relation', 'affinity',
                       'impression', 'important_memories_json', 'recent_notes', 'memo',
                       'legacy_fields_json'
                   )",
                &[],
            )
            .expect("inspect retired relationship columns")
            .get::<_, i64>(0);
        assert_eq!(retired_relationship_column_count, 0);

        let person_binding_column_count = client
            .query_one(
                "SELECT count(*) FROM information_schema.columns
                 WHERE table_schema = 'yichen_xingshi'
                   AND table_name = 'relationship_account_bindings'
                   AND column_name = 'person_id'",
                &[],
            )
            .expect("inspect person binding column")
            .get::<_, i64>(0);
        assert_eq!(person_binding_column_count, 1);

        let binding_profile_constraint = client
            .query_one(
                "SELECT pg_get_constraintdef(oid)
                 FROM pg_constraint
                 WHERE connamespace = 'yichen_xingshi'::regnamespace
                   AND conname = 'formal_settings_binding_profile_id_check'",
                &[],
            )
            .expect("read current binding profile constraint")
            .get::<_, String>(0);
        assert!(binding_profile_constraint.contains("xingshi.default.formal.v2.long_task"));
        assert!(!binding_profile_constraint.contains("v1.no_knowledge"));

        let step_constraint = client
            .query_one(
                "SELECT pg_get_constraintdef(oid)
                 FROM pg_constraint
                 WHERE connamespace = 'yichen_xingshi'::regnamespace
                   AND conname = 'formal_steps_kind_check'",
                &[],
            )
            .expect("read current step constraint")
            .get::<_, String>(0);
        for current in [
            "daily_event",
            "daily_cognition_and_temporary_knowledge",
            "daily_relationship_and_organization",
            "weekly_journal_write",
            "monthly_journal_write",
            "yearly_journal_write",
        ] {
            assert!(step_constraint.contains(current));
        }
        for retired in [
            "daily_cognition_query_plan",
            "daily_self_reflection",
            "weekly_branch_cognition",
        ] {
            assert!(!step_constraint.contains(retired));
        }
    }

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop PostgreSQL");
}

fn migration_sets() -> Vec<MigrationSet> {
    vec![
        job_migration_set().expect("jobs migration"),
        journal_migration_set().expect("journal migration"),
        mod_store_migration_set().expect("mod store migration"),
        resource_migration_set().expect("resource migration"),
        external_collection_migration_set().expect("external collection migration"),
        server_migration_set().expect("server migration"),
        transfer_migration_set().expect("transfer migration"),
        xingshi_resource_migration_set().expect("XingShi resource migration"),
        xingshi_knowledge_migration_set().expect("XingShi knowledge migration"),
        xingshi_formal_migration_set().expect("XingShi formal migration"),
    ]
}
