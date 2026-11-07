#![cfg(all(windows, feature = "worker-proof"))]
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
use sha2::{Digest, Sha256};
use std::{fs, os::windows::ffi::OsStringExt, path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, TransferSink, TransferSource};

fn unique() -> String {
    let mut bytes = [0; 16]; getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32), member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}

struct SourceGuard {
    source: Arc<Mutex<LocalFileTransferSource>>,
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
}
impl AuthorizationGuard for SourceGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if context != &self.context || descriptor != &self.descriptor { return Err(CoreError::AuthorizationDenied); }
        // This adapter performs a real, nonempty A1-qualified held-source read.
        // It is not Host intake or the canonical download-acceptance CAS.
        self.source.lock().unwrap().read_chunk(&descriptor.source, 0, 1)
            .map(|_| ()).map_err(|_| CoreError::AuthorizationDenied)
    }
}

struct RefusePrepared(postgres::Client);
impl Drop for RefusePrepared {
    fn drop(&mut self) {
        let _ = self.0.batch_execute("DROP TRIGGER IF EXISTS fixture_preparation_refuse ON yichen_local_files.staging; DROP FUNCTION IF EXISTS yichen_local_files.fixture_preparation_refuse();");
    }
}

fn reopen(manager: &Arc<LocalFileManager>, actor: &TrustedFileActor, operation: &str,
    source: &DownloadPreparationSource) -> LocalFileTransferSink {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match manager.reopen_download_preparation(actor, operation, source) {
            Ok(sink) => return sink,
            Err(FileError::Conflict) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("exact original stage reopen: {error}"),
        }
    }
}

fn wait_writer_release(stage: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(stage) {
            Ok(file) => { drop(file); return; }
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < deadline =>
                std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("owned diagnostic no-write open after cap Drop: {error}"),
        }
    }
}

#[test]
#[ignore = "normal proto4 worker + isolated real A1/PG and owned synthetic staging only"]
fn normal_worker_pre_enqueue_preparation_original_lookup_and_descriptor_cas() {
    let fixture = fixture::Fixture::for_download_preparation();
    let bytes = b"synthetic raw native file download";
    fs::write(fixture.files.join("source.bin"), bytes).unwrap();
    let real = fixture.authorization.clone();
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal same-version worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), real.clone(),
        fixture.binding(), FileWorkerConfig::production(executable)).unwrap());
    *real.manager.lock().unwrap() = Arc::downgrade(&manager);
    let native_owner = local_actor(&real);
    let remote = member(&real);
    manager.configure_root(&native_owner, "configure", "root", &fixture.connected(), false, None, false).unwrap();
    let private = manager.configure_private_control(&native_owner, "private", "root").unwrap();
    let root = manager.configure_root(&native_owner, "publish", "root", &fixture.connected(), true, Some(private.security_generation), false).unwrap();
    real.permit_root(&root);
    let root_view = manager.enter_root(&remote, "root", 500).unwrap();
    let page = manager.list(&remote, &LocalFileListRequest { directory_ref: root_view.entry_ref,
        cursor: None, page_size: 64 }, 501).unwrap();
    let entry = page.entries.iter().find(|entry| entry.display_name == "source.bin").unwrap();
    let selection = DownloadPreparationSource { source_id: real.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: real.member.clone(), device_id: real.device.clone() },
        entry_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), total_bytes: entry.byte_length.unwrap() };
    let limits = FileTransferLimits::default();
    let started = Instant::now();
    let mut sink = manager.prepare_selected_download_receiver_durable(&native_owner, &fixture.files,
        "received.bin", "download-operation", &selection, limits, 502).unwrap();
    let staging = sink.staging_id().to_owned();
    let before = manager.lookup_download_preparation(&native_owner, "download-operation").unwrap();
    assert_eq!(before.state, DownloadPreparationState::Prepared);
    assert_eq!(before.source, selection);
    assert!(before.descriptor.is_none());
    assert_eq!(before.sink_object.as_ref(), Some(sink.sink_object()));
    assert!(!fixture.files.join("received.bin").exists());
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&native_owner, &fixture.files,
        "received.bin", "download-operation", &selection, limits, 503), Err(FileError::Conflict)));
    assert!(matches!(manager.reopen_download_preparation(&native_owner, "download-operation", &selection), Err(FileError::Conflict)), "active native writer remains exclusive");
    assert!(matches!(manager.lookup_download_preparation(&remote, "download-operation"), Err(FileError::Denied)));
    let mut wrong_source = selection.clone();
    wrong_source.entry_ref = "a".repeat(64);
    assert!(matches!(manager.reopen_download_preparation(&native_owner, "download-operation", &wrong_source), Err(FileError::Conflict)));

    // The full object generation is obtained only after the original passive
    // preparation, from strict actor-qualified source admission and describe.
    let source = manager.transfer_source(&remote, &entry.entry_ref, &entry.revision, limits, 504).unwrap();
    let source = Arc::new(Mutex::new(source));
    let actual_source = source.lock().unwrap().describe().unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity { protocol_version: 1, source_id: real.workspace.clone(),
            transfer_id: "canonical-fixture".into(), idempotency_key: "download-operation".into() },
        direction: TransferDirection::Download, source: actual_source.object.clone(), sink: sink.sink_object().clone(),
        total_bytes: actual_source.total_bytes, chunk_bytes: 65536, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha(bytes)) };
    descriptor.validate().unwrap();
    assert!(sink.write_chunk(&descriptor, &staging, 0, bytes).is_err(), "no body before actual descriptor binding");
    let stored: serde_json::Value = fixture.connect_file().query_one(
        "SELECT staging_json FROM yichen_local_files.staging WHERE operation_id='download-operation'", &[]).unwrap().get(0);
    assert!(stored["stage_creation_time"].as_i64().unwrap() > 0);
    let stage_path = fixture.files.join(std::ffi::OsString::from_wide(&root.private_control.as_ref().unwrap().name_utf16))
        .join(stored["stage_name"].as_str().unwrap());
    assert_eq!(fs::metadata(&stage_path).unwrap().len(), 0);
    drop(sink); // Discarding an acknowledged prepared result loses no intent.
    wait_writer_release(&stage_path);
    let mut changed_birth = stored.clone();
    changed_birth["stage_creation_time"] = serde_json::json!(stored["stage_creation_time"].as_i64().unwrap() + 1);
    fixture.connect_file().execute("UPDATE yichen_local_files.staging SET staging_json=$1 WHERE operation_id='download-operation'",
        &[&changed_birth]).unwrap();
    assert!(matches!(manager.reopen_download_preparation(&native_owner, "download-operation", &selection), Err(FileError::Conflict)),
        "same stage name/ID is insufficient when the durable birth differs");
    fixture.connect_file().execute("UPDATE yichen_local_files.staging SET staging_json=$1 WHERE operation_id='download-operation'",
        &[&stored]).unwrap();
    sink = reopen(&manager, &native_owner, "download-operation", &selection);
    assert_eq!(sink.staging_id(), staging);
    let context = AuthenticatedTransferContext { source_id: real.workspace.clone(), actor: selection.actor.clone(),
        session_binding: "4".repeat(32), connection_epoch: 1 };
    let guard = Arc::new(SourceGuard { source: source.clone(), context: context.clone(), descriptor: descriptor.clone() });
    let mut wrong_descriptor = descriptor.clone();
    wrong_descriptor.source.object_id = "a".repeat(64);
    assert!(sink.bind_download_descriptor(&wrong_descriptor, &context, guard.clone()).is_err());
    assert_eq!(manager.lookup_download_preparation(&native_owner, "download-operation").unwrap().state, DownloadPreparationState::Prepared);
    sink.bind_download_descriptor(&descriptor, &context, guard.clone()).unwrap();
    // Deliberately discard the actual completed CAS reply: original id lookup
    // recovers Bound, not a second staging object or a new canonical Enqueue.
    drop(sink);
    let bound = manager.lookup_download_preparation(&native_owner, "download-operation").unwrap();
    assert_eq!(bound.state, DownloadPreparationState::Bound);
    assert_eq!(bound.descriptor.as_ref(), Some(&descriptor));
    assert!(matches!(manager.reopen_download_preparation(&native_owner, "download-operation", &selection), Err(FileError::Conflict)));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut resumed = loop {
        match manager.resume_download_receiver(&native_owner, &staging, &descriptor, &context, guard.clone()) {
            Ok(sink) => break sink,
            Err(FileError::Conflict) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("bound exact stage resume: {error}"),
        }
    };
    let raw = source.lock().unwrap().read_chunk(&actual_source.object, 0, bytes.len() as u32).unwrap();
    resumed.write_chunk(&descriptor, &staging, 0, &raw).unwrap();
    let chunk = VerifiedTransferChunk { offset: 0, length: bytes.len() as u32, sha256: sha(bytes) };
    resumed.record_verified_download_chunk(&descriptor, &staging, &chunk).unwrap();
    assert_eq!(resumed.verified_staging_chunks(&descriptor, &staging, None, 16).unwrap().chunks, vec![chunk]);
    let receipt = resumed.commit(CommitRequest { descriptor: &descriptor, staging_id: &staging,
        sha256: descriptor.expected_sha256.as_deref().unwrap() }, &context, guard.as_ref()).unwrap();
    assert_eq!(fs::read(fixture.files.join("received.bin")).unwrap(), bytes);
    assert_eq!(manager.lookup_effect(&native_owner, "download-operation").unwrap().unwrap().state, LocalFileEffectState::Applied);
    drop(resumed);
    drop(guard);

    let mut refusal = RefusePrepared(fixture.connect_file());
    refusal.0.batch_execute("CREATE FUNCTION yichen_local_files.fixture_preparation_refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='unknown-preparation' AND NEW.preparation_state='prepared' THEN RAISE EXCEPTION 'owned metadata rollback after actual stage create'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_preparation_refuse BEFORE UPDATE ON yichen_local_files.staging FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_preparation_refuse();").unwrap();
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&native_owner, &fixture.files,
        "never-created.bin", "unknown-preparation", &selection, limits, 505), Err(FileError::IntakeUncertain)));
    drop(refusal);
    let unknown = manager.lookup_download_preparation(&native_owner, "unknown-preparation").unwrap();
    assert_eq!(unknown.state, DownloadPreparationState::Preparing);
    assert!(unknown.sink_object.is_none() && unknown.descriptor.is_none());
    assert!(matches!(manager.reopen_download_preparation(&native_owner, "unknown-preparation", &selection), Err(FileError::EffectUncertain)));
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&native_owner, &fixture.files,
        "never-created.bin", "unknown-preparation", &selection, limits, 506), Err(FileError::Conflict)));
    assert!(!fixture.files.join("never-created.bin").exists());
    let root_view = manager.enter_root(&native_owner, "root", 507).unwrap();
    let later = manager.mutate(&native_owner, &LocalFileMutationRequest { operation_id: "after-unknown-preparation".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: root_view.entry_ref, name: "later.bin".into() } }, 508).unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    let count: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.staging WHERE operation_id IS NOT NULL", &[]).unwrap().get(0);
    assert_eq!(count, 2);
    let lifetime = manager.native_lifecycle();
    drop(source);
    lifetime.request_stop();
    assert!(lifetime.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    fs::write(fixture.root.join("preparation-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "protocol": yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION, "normal_worker": true,
        "elapsed_us": started.elapsed().as_micros(), "stage_count": count, "stage_birth": stored["stage_creation_time"],
        "prepared_reopened_original_id": staging, "bound_descriptor_recovered": bound.descriptor,
        "pre_bind_bytes": 0, "raw_bytes": bytes.len(), "receipt": receipt, "unknown_state": unknown.state,
        "unknown_not_replayed": true, "later": later, "actual_worker_exit": lifetime.actual_exit(),
        "scope": "owned PG/real A1/production worker native ports; no signed Host/canonical admission/UI/SMB/TTL cleanup"
    })).unwrap()).unwrap();
}
