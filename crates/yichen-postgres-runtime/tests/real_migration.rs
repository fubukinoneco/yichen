use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationApplyHook, MigrationDefinition,
    MigrationModuleId, MigrationSet, PostgresClusterInitializer, PostgresProcessManager,
    PostgresRuntimeErrorKind, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/postgresql-migration")
            .join(format!(
                "{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).expect("create migration test root");
        Self(root.canonicalize().expect("canonical test root"))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove migration test root");
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn applies_owned_migrations_and_rolls_back_failed_version() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime");
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let secret = "a".repeat(64);
    let credential = BootstrapCredential::from_secret(&secret).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    let port = match manager.start().expect("start PostgreSQL") {
        yichen_postgres_runtime::PostgresStartOutcome::Started { port }
        | yichen_postgres_runtime::PostgresStartOutcome::AlreadyRunning { port } => port,
    };
    let workspace =
        WorkspaceDatabaseKey::new("cccccccccccccccccccccccccccccccc").expect("workspace");
    let target = DatabaseTarget::workspace(&workspace);
    let module = MigrationModuleId::new("example.notes").expect("module");
    let first_sql = "CREATE TABLE notes(id bigint PRIMARY KEY, body text NOT NULL);";

    {
        let catalog = manager.database_catalog().expect("catalog");
        catalog
            .ensure_workspace_database(&workspace)
            .expect("workspace database");
        let version_one = MigrationSet::new(
            module.clone(),
            vec![MigrationDefinition::new(1, first_sql).expect("version one")],
        )
        .expect("migration set");
        let first_report = catalog
            .apply_migrations(&target, &version_one)
            .expect("apply version one");
        assert_eq!(first_report.previous_version, 0);
        assert_eq!(first_report.current_version, 1);
        assert_eq!(first_report.applied_versions, [1]);
        assert!(
            catalog
                .apply_migrations(&target, &version_one)
                .expect("idempotent migration")
                .applied_versions
                .is_empty()
        );

        let changed_history = MigrationSet::new(
            module.clone(),
            vec![
                MigrationDefinition::new(1, "CREATE TABLE notes(id integer);")
                    .expect("changed version one"),
            ],
        )
        .expect("changed set");
        assert_eq!(
            catalog
                .apply_migrations(&target, &changed_history)
                .expect_err("changed history must fail")
                .kind(),
            PostgresRuntimeErrorKind::MigrationHistoryMismatch
        );

        let failing_version_two = MigrationSet::new(
            module.clone(),
            vec![
                MigrationDefinition::new(1, first_sql).expect("version one"),
                MigrationDefinition::new(
                    2,
                    "CREATE TABLE should_rollback(id integer); INSERT INTO missing_table(id) VALUES (1);",
                )
                .expect("failing version two"),
            ],
        )
        .expect("failing set")
        .with_apply_hooks(vec![MigrationApplyHook::new(
            2,
            "CREATE TABLE migration_hook_marker(id integer PRIMARY KEY); INSERT INTO migration_hook_marker(id) VALUES (1);",
        )
        .expect("failing migration hook")])
        .expect("hooked failing set");
        assert_eq!(
            catalog
                .apply_migrations(&target, &failing_version_two)
                .expect_err("failing migration must roll back")
                .kind(),
            PostgresRuntimeErrorKind::MigrationApplyFailed
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT to_regclass('public.should_rollback') IS NULL"
            ),
            "t"
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT to_regclass('public.migration_hook_marker') IS NULL"
            ),
            "t"
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT max(version) FROM yichen_runtime.schema_migrations WHERE module_name='example.notes'"
            ),
            "1"
        );

        let completion_failure = MigrationSet::new(
            module.clone(),
            vec![
                MigrationDefinition::new(1, first_sql).expect("first migration"),
                MigrationDefinition::new(2, "ALTER TABLE notes ADD COLUMN title text;")
                    .expect("second migration"),
            ],
        )
        .expect("completion failure set")
        .with_apply_hooks(vec![
            MigrationApplyHook::new(2, "CREATE TABLE completion_marker(id integer);")
                .expect("prepare completion")
                .with_completion_sql("INSERT INTO missing_completion_table VALUES(1);")
                .expect("completion SQL"),
        ])
        .expect("hooked completion failure");
        assert_eq!(
            catalog
                .apply_migrations(&target, &completion_failure)
                .expect_err("completion error rolls back entire migration")
                .kind(),
            PostgresRuntimeErrorKind::MigrationApplyFailed
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT to_regclass('public.completion_marker') IS NULL AND NOT EXISTS(SELECT 1 FROM information_schema.columns WHERE table_name='notes' AND column_name='title')"
            ),
            "t"
        );

        let valid_version_two = MigrationSet::new(
            module.clone(),
            vec![
                MigrationDefinition::new(1, first_sql).expect("version one"),
                MigrationDefinition::new(2, "ALTER TABLE notes ADD COLUMN title text;")
                    .expect("version two"),
            ],
        )
        .expect("valid set")
        .with_apply_hooks(vec![MigrationApplyHook::new(
            2,
            "CREATE TABLE migration_hook_marker(id integer PRIMARY KEY); INSERT INTO migration_hook_marker(id) VALUES (1) ON CONFLICT (id) DO NOTHING;",
        )
        .expect("valid migration hook").with_completion_sql("ALTER TABLE migration_hook_marker ADD COLUMN completed boolean NOT NULL DEFAULT true;")
        .expect("valid completion hook")])
        .expect("hooked valid set");
        assert_eq!(
            catalog
                .apply_migrations(&target, &valid_version_two)
                .expect("apply version two")
                .applied_versions,
            [2]
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT count(*) FROM migration_hook_marker"
            ),
            "1"
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT completed FROM migration_hook_marker WHERE id=1"
            ),
            "t"
        );
        assert!(
            catalog
                .apply_migrations(&target, &valid_version_two)
                .expect("hooked migration remains idempotent")
                .applied_versions
                .is_empty()
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT count(*) FROM migration_hook_marker"
            ),
            "1"
        );

        psql_scalar(
            &runtime,
            port,
            &secret,
            target.database_name(),
            "INSERT INTO yichen_runtime.schema_migrations(module_name,version,checksum) VALUES ('example.notes',3,repeat('0',64)); SELECT 1",
        );
        assert_eq!(
            catalog
                .apply_migrations(&target, &valid_version_two)
                .expect_err("database ahead must fail")
                .kind(),
            PostgresRuntimeErrorKind::MigrationDatabaseAhead
        );
    }

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop PostgreSQL");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn concurrent_catalogs_apply_each_migration_exactly_once() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime");
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let secret = "b".repeat(64);
    let credential = BootstrapCredential::from_secret(&secret).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    let port = match manager.start().expect("start PostgreSQL") {
        yichen_postgres_runtime::PostgresStartOutcome::Started { port }
        | yichen_postgres_runtime::PostgresStartOutcome::AlreadyRunning { port } => port,
    };
    let workspace =
        WorkspaceDatabaseKey::new("dddddddddddddddddddddddddddddddd").expect("workspace");
    let target = DatabaseTarget::workspace(&workspace);
    let module = MigrationModuleId::new("example.concurrent").expect("module");
    let set = MigrationSet::new(
        module,
        vec![
            MigrationDefinition::new(
                1,
                "SELECT pg_sleep(0.5); CREATE TABLE migration_race(id bigint PRIMARY KEY);",
            )
            .expect("version one"),
            MigrationDefinition::new(
                2,
                "INSERT INTO migration_race(id) VALUES (1); ALTER TABLE migration_race ADD COLUMN note text;",
            )
            .expect("version two"),
        ],
    )
    .expect("migration set");

    {
        let provisioner = manager.database_catalog().expect("provisioner catalog");
        provisioner
            .ensure_workspace_database(&workspace)
            .expect("workspace database");
        let first_catalog = manager.database_catalog().expect("first catalog");
        let second_catalog = manager.database_catalog().expect("second catalog");
        let barrier = Arc::new(Barrier::new(3));
        let first_target = target.clone();
        let second_target = target.clone();
        let first_set = set.clone();
        let second_set = set.clone();

        let (first, second) = std::thread::scope(|scope| {
            let first_barrier = Arc::clone(&barrier);
            let first = scope.spawn(move || {
                first_barrier.wait();
                first_catalog.apply_migrations(&first_target, &first_set)
            });
            let second_barrier = Arc::clone(&barrier);
            let second = scope.spawn(move || {
                second_barrier.wait();
                second_catalog.apply_migrations(&second_target, &second_set)
            });
            barrier.wait();
            (
                first.join().expect("first migration thread"),
                second.join().expect("second migration thread"),
            )
        });
        let first = first.expect("first concurrent migration succeeds");
        let second = second.expect("second concurrent migration succeeds");
        let mut applied = [first.applied_versions, second.applied_versions];
        applied.sort_by_key(Vec::len);
        assert!(applied[0].is_empty());
        assert_eq!(applied[1], [1, 2]);
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT count(*) || ':' || count(DISTINCT version) || ':' || max(version) FROM yichen_runtime.schema_migrations WHERE module_name='example.concurrent'"
            ),
            "2:2:2"
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT count(*) FROM migration_race"
            ),
            "1"
        );
    }

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop PostgreSQL");
}

fn psql_scalar(runtime: &Path, port: u16, secret: &str, database: &str, sql: &str) -> String {
    let output = Command::new(runtime.join("bin/psql.exe"))
        .arg("--no-password")
        .arg("--host=127.0.0.1")
        .arg(format!("--port={port}"))
        .arg("--username=yichen_runtime")
        .arg(format!("--dbname={database}"))
        .arg("--tuples-only")
        .arg("--no-align")
        .arg("--quiet")
        .arg(format!("--command={sql}"))
        .env("PGPASSWORD", secret)
        .output()
        .expect("run psql");
    assert!(output.status.success(), "psql command must succeed");
    String::from_utf8(output.stdout)
        .expect("UTF-8 psql output")
        .trim()
        .to_owned()
}
