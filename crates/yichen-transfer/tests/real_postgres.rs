use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_contracts::{
    LocalTransferRequest, RemoteDownloadRequest, TaskProgress, TransferDirection, TransferRecord,
    TransferState,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_transfer::{
    PostgresTransferStore, RemoteDownloadCheckpoint, RemoteSourceFingerprint, TransferPrivateStore,
    transfer_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn transfer_request_and_completion_use_real_postgres() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-transfer-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("t".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &transfer_migration_set().expect("migration"))
        .expect("apply migration");
    let store = PostgresTransferStore::new(catalog.connect(&target).expect("connect"));
    let request = LocalTransferRequest {
        transfer_id: "transfer-01".to_owned(),
        source_reference_id: "source-01".to_owned(),
        target_reference_id: "target-01".to_owned(),
    };
    store
        .create_pending("job-01", "step-01", request.clone())
        .expect("create pending");
    assert_eq!(
        store.load("job-01", "step-01").expect("load pending"),
        request
    );
    let record = TransferRecord {
        transfer_id: "transfer-01".to_owned(),
        job_id: "job-01".to_owned(),
        direction: TransferDirection::LocalCopy,
        state: TransferState::Completed,
        source_reference_id: "source-01".to_owned(),
        target_reference_id: "target-01".to_owned(),
        size_bytes: 42,
        progress: TaskProgress::new(42, Some(42), None).expect("progress"),
        error: None,
        revision: 1,
    };
    store.store_completed(&record).expect("complete");
    assert_eq!(
        store.completed("transfer-01").expect("read completed"),
        Some(record.clone())
    );
    assert!(store.load("job-01", "step-01").is_err());
    assert!(store.store_completed(&record).is_err());
    let remote_request = RemoteDownloadRequest {
        transfer_id: "transfer-remote-01".to_owned(),
        source_workspace_id: "workspace-remote".to_owned(),
        source_object_id: "object-01".to_owned(),
        target_reference_id: "target-remote-01".to_owned(),
    };
    store
        .create_remote_download("job-remote-01", "step-01", remote_request.clone())
        .expect("create remote request");
    assert_eq!(
        store
            .load_remote_download("job-remote-01", "step-01")
            .expect("load remote request"),
        remote_request
    );
    let mut checkpoint = RemoteDownloadCheckpoint {
        fingerprint: RemoteSourceFingerprint {
            size_bytes: 2_000_000,
            modified_at_unix_ms: 1_000,
            version_id: "version-01".to_owned(),
        },
        completed_bytes: 1_048_576,
        temporary_id: "0123456789abcdef0123456789abcdef".to_owned(),
    };
    let revision = store
        .save_remote_checkpoint("transfer-remote-01", &checkpoint, None, 2_000)
        .expect("insert checkpoint");
    assert_eq!(revision, 1);
    assert!(
        store
            .save_remote_checkpoint("transfer-remote-01", &checkpoint, None, 2_001)
            .is_err()
    );
    checkpoint.completed_bytes = 2_000_000;
    let revision = store
        .save_remote_checkpoint("transfer-remote-01", &checkpoint, Some(revision), 2_002)
        .expect("update checkpoint");
    let stored = store
        .load_remote_checkpoint("transfer-remote-01")
        .expect("load checkpoint")
        .expect("stored checkpoint");
    assert_eq!(stored.checkpoint, checkpoint);
    assert_eq!(stored.revision, revision);
    assert!(
        store
            .delete_remote_checkpoint("transfer-remote-01", 1)
            .is_err()
    );
    store
        .delete_remote_checkpoint("transfer-remote-01", revision)
        .expect("delete checkpoint");
    assert!(
        store
            .load_remote_checkpoint("transfer-remote-01")
            .expect("checkpoint query")
            .is_none()
    );

    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}
