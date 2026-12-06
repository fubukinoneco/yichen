use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_postgres_runtime::{
    BootstrapCredential, ClusterInitOutcome, ClusterState, PostgresClusterInitializer,
    PostgresRuntimeErrorKind,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/postgresql-init")
            .join(format!(
                "{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root).expect("create PostgreSQL test root");
        Self(root.canonicalize().expect("canonical test root"))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove PostgreSQL test root");
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn initializes_real_cluster_with_loopback_scram_and_no_secret_leak() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime");
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let credential = BootstrapCredential::generate().expect("generate credential");
    let initializer =
        PostgresClusterInitializer::new(runtime, &cluster).expect("create initializer");

    assert_eq!(initializer.inspect(), ClusterState::Missing);
    assert_eq!(
        initializer
            .initialize(&credential)
            .expect("initialize real cluster"),
        ClusterInitOutcome::Created
    );
    assert_eq!(initializer.inspect(), ClusterState::Ready);
    assert_eq!(
        initializer
            .initialize(&credential)
            .expect("reuse ready cluster"),
        ClusterInitOutcome::AlreadyReady
    );

    let config = fs::read_to_string(cluster.join("postgresql.conf")).expect("read config");
    let hba = fs::read_to_string(cluster.join("pg_hba.conf")).expect("read hba");
    assert!(config.contains("listen_addresses = '127.0.0.1'"));
    assert!(hba.contains("127.0.0.1/32 scram-sha-256"));
    assert!(!config.contains(credential.expose_secret()));
    assert!(!hba.contains(credential.expose_secret()));
    assert!(!fixture.0.read_dir().expect("read test root").any(|entry| {
        entry
            .expect("directory entry")
            .file_name()
            .to_string_lossy()
            .contains("password")
    }));
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn refuses_non_empty_invalid_cluster_without_deleting_it() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("canonical runtime");
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    fs::create_dir(&cluster).expect("create invalid cluster");
    fs::write(cluster.join("important-user-file"), b"keep").expect("write user fixture");
    let initializer =
        PostgresClusterInitializer::new(runtime, &cluster).expect("create initializer");
    let credential = BootstrapCredential::generate().expect("generate credential");

    let error = initializer
        .initialize(&credential)
        .expect_err("invalid existing cluster must fail");
    assert_eq!(
        error.kind(),
        PostgresRuntimeErrorKind::ExistingClusterInvalid
    );
    assert_eq!(
        fs::read(cluster.join("important-user-file")).expect("preserved fixture"),
        b"keep"
    );
}
