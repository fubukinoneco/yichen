use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseProvisionOutcome, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/postgresql-database")
            .join(format!(
                "{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).expect("create PostgreSQL database test root");
        Self(root.canonicalize().expect("canonical test root"))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove PostgreSQL database test root");
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn provisions_system_and_physically_separate_workspace_databases() {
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
    let started = manager.start().expect("start PostgreSQL");
    let port = match started {
        yichen_postgres_runtime::PostgresStartOutcome::Started { port }
        | yichen_postgres_runtime::PostgresStartOutcome::AlreadyRunning { port } => port,
    };
    let workspace_a =
        WorkspaceDatabaseKey::new("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").expect("workspace A");
    let workspace_b =
        WorkspaceDatabaseKey::new("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").expect("workspace B");

    {
        let catalog = manager.database_catalog().expect("database catalog");
        assert_eq!(
            catalog.ensure_system_database().expect("system database"),
            DatabaseProvisionOutcome::Created
        );
        assert_eq!(
            catalog
                .ensure_workspace_database(&workspace_a)
                .expect("workspace A database"),
            DatabaseProvisionOutcome::Created
        );
        assert_eq!(
            catalog
                .ensure_workspace_database(&workspace_b)
                .expect("workspace B database"),
            DatabaseProvisionOutcome::Created
        );
        assert_eq!(
            catalog
                .ensure_workspace_database(&workspace_a)
                .expect("idempotent workspace database"),
            DatabaseProvisionOutcome::AlreadyExists
        );
        assert!(
            catalog
                .database_exists(&DatabaseTarget::system())
                .expect("system database exists")
        );
    }

    let database_a = DatabaseTarget::workspace(&workspace_a);
    let database_b = DatabaseTarget::workspace(&workspace_b);
    assert_eq!(
        psql_scalar(
            &runtime,
            port,
            &secret,
            database_a.database_name(),
            "CREATE TABLE isolation_probe(value integer); SELECT current_database()"
        ),
        database_a.database_name()
    );
    assert_eq!(
        psql_scalar(
            &runtime,
            port,
            &secret,
            database_b.database_name(),
            "SELECT to_regclass('public.isolation_probe') IS NULL"
        ),
        "t"
    );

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
    assert!(
        output.status.success(),
        "psql failed with status {:?}",
        output.status.code()
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 psql output")
        .trim()
        .to_owned()
}
