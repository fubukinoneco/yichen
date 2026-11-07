use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_journal::journal_migration_set;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn journal_migrations_apply_both_versions_and_are_idempotent_on_real_postgres() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-journal-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    let migrations = journal_migration_set().expect("migration");
    let initial = catalog
        .migration_status(&target, &migrations)
        .expect("initial migration status");
    assert_eq!(initial.current_version, 0);
    assert_eq!(initial.target_version, 2);
    assert_eq!(initial.pending_versions, vec![1, 2]);

    let applied = catalog
        .apply_migrations(&target, &migrations)
        .expect("apply migrations");
    assert_eq!(applied.previous_version, 0);
    assert_eq!(applied.current_version, 2);
    assert_eq!(applied.applied_versions, vec![1, 2]);

    let mut client = catalog.connect(&target).expect("connect");
    let schema = client
        .query_one(
            "SELECT to_regclass('yichen_journal.entries') IS NOT NULL,
                    to_regclass('yichen_journal.journal_entries_updated_idx') IS NOT NULL,
                    to_regclass('yichen_journal.journal_entries_visible_updated_idx') IS NOT NULL,
                    EXISTS (
                        SELECT 1 FROM information_schema.columns
                        WHERE table_schema = 'yichen_journal' AND table_name = 'entries'
                          AND column_name = 'deleted_at_unix_ms' AND data_type = 'bigint'
                    )",
            &[],
        )
        .expect("migrated schema");
    for column in 0..4_usize {
        assert!(schema.get::<_, bool>(column));
    }
    let history = client
        .query(
            "SELECT version, checksum FROM yichen_runtime.schema_migrations
             WHERE module_name = $1 ORDER BY version",
            &[&migrations.module().as_str()],
        )
        .expect("migration history");
    assert_eq!(history.len(), migrations.migrations().len());
    for (row, migration) in history.iter().zip(migrations.migrations()) {
        assert_eq!(
            row.get::<_, i32>(0),
            i32::try_from(migration.version()).expect("SQL migration version")
        );
        assert_eq!(row.get::<_, String>(1), migration.checksum());
    }
    drop(client);

    let repeated = catalog
        .apply_migrations(&target, &migrations)
        .expect("idempotent migration application");
    assert_eq!(repeated.previous_version, 2);
    assert_eq!(repeated.current_version, 2);
    assert!(repeated.applied_versions.is_empty());
    let status = catalog
        .migration_status(&target, &migrations)
        .expect("final migration status");
    assert_eq!(status.current_version, 2);
    assert_eq!(status.target_version, 2);
    assert!(status.pending_versions.is_empty());

    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}
