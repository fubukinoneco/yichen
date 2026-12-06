use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_postgres_runtime::{
    BackupKind, BootstrapCredential, DatabaseBackup, DatabaseTarget, MigrationDefinition,
    MigrationModuleId, MigrationSet, PostgresBackupService, PostgresClusterInitializer,
    PostgresProcessManager, PostgresRuntimeErrorKind, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/postgresql-backup")
            .join(format!(
                "{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).expect("create backup test root");
        Self(root.canonicalize().expect("canonical test root"))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove backup test root");
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn creates_manual_and_pre_migration_backups_and_validates_isolated_restore() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime");
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let backups = fixture.0.join("backups");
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
        WorkspaceDatabaseKey::new("dddddddddddddddddddddddddddddddd").expect("workspace");
    let target = DatabaseTarget::workspace(&workspace);
    let module = MigrationModuleId::new("example.backup").expect("module");
    let version_one_sql = "CREATE TABLE notes(id bigint PRIMARY KEY, body text NOT NULL); INSERT INTO notes VALUES (1, 'original');";

    {
        let catalog = manager.database_catalog().expect("catalog");
        catalog
            .ensure_workspace_database(&workspace)
            .expect("workspace database");
        let version_one = MigrationSet::new(
            module.clone(),
            vec![MigrationDefinition::new(1, version_one_sql).expect("version one")],
        )
        .expect("version one set");
        catalog
            .apply_migrations(&target, &version_one)
            .expect("initialize schema");

        let service =
            PostgresBackupService::new(&catalog, &backups, "0.1.0").expect("backup service");
        let manual = service
            .create_backup(&target, BackupKind::Manual)
            .expect("manual backup");
        assert_eq!(manual.manifest().kind, BackupKind::Manual);
        assert!(manual.directory().join("database.dump").is_file());
        assert!(manual.directory().join("manifest.json").is_file());
        let loaded =
            DatabaseBackup::load(&backups, &manual.manifest().backup_id).expect("reload backup");
        assert_eq!(loaded.manifest(), manual.manifest());

        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "UPDATE notes SET body='current'; SELECT body FROM notes WHERE id=1"
            ),
            "current"
        );
        let validation = service.validate_restore(&manual).expect("validate restore");
        assert!(validation.temporary_database_removed);
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                target.database_name(),
                "SELECT body FROM notes WHERE id=1"
            ),
            "current",
            "restore validation must not replace the current database"
        );
        assert_eq!(
            psql_scalar(
                &runtime,
                port,
                &secret,
                "postgres",
                "SELECT count(*) FROM pg_database WHERE datname LIKE 'yichen_restore_%'"
            ),
            "0"
        );

        let version_two = MigrationSet::new(
            module,
            vec![
                MigrationDefinition::new(1, version_one_sql).expect("version one"),
                MigrationDefinition::new(2, "ALTER TABLE notes ADD COLUMN title text;")
                    .expect("version two"),
            ],
        )
        .expect("version two set");
        let migrated = service
            .apply_migrations_with_backup(&target, &version_two)
            .expect("migration with backup");
        assert_eq!(
            migrated.backup.manifest().kind,
            BackupKind::MigrationPreflight
        );
        assert_eq!(migrated.migration.applied_versions, [2]);

        let mut dump = OpenOptions::new()
            .append(true)
            .open(manual.directory().join("database.dump"))
            .expect("open dump for corruption fixture");
        dump.write_all(b"corruption").expect("corrupt dump fixture");
        assert_eq!(
            service
                .validate_restore(&manual)
                .expect_err("corrupt dump must fail before restore")
                .kind(),
            PostgresRuntimeErrorKind::BackupIntegrityFailed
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
