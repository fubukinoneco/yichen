#![cfg(all(windows, feature = "worker-proof"))]
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

use sha2::{Digest, Sha256};
use std::{fs, os::windows::ffi::OsStringExt, path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_transfer::{core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    DISCONNECTION_RETENTION_MS, TransferSink, TransferSource}, CanonicalTransferTerminalReason,
    PostgresTransferStore, TaskVisibility};

fn unique() -> String {
    let mut bytes = [0; 16]; getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn context(a: &authorization::RealAuthorization) -> AuthenticatedTransferContext {
    AuthenticatedTransferContext { source_id: a.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: a.member.clone(), device_id: a.device.clone() },
        session_binding: "4".repeat(32), connection_epoch: 1 }
}
fn identity(source: &str, operation: &str) -> UnifiedTransferIdentity {
    UnifiedTransferIdentity { protocol_version: 1, source_id: source.into(),
        transfer_id: unique(), idempotency_key: operation.into() }
}
fn entry(manager: &LocalFileManager, actor: &TrustedFileActor, name: &str, now: u64) -> LocalFileEntryView {
    let root = manager.enter_root(actor, "root", now).unwrap();
    manager.list(actor, &LocalFileListRequest { directory_ref: root.entry_ref, cursor: None, page_size: 64 },
        now + 1).unwrap().entries.into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn wait_writer_release(path: &Path) {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => { drop(file); return; }
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < until =>
                std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("owned exact writer release: {error}"),
        }
    }
}
fn binding(fixture: &fixture::Fixture, operation: &str) -> serde_json::Value {
    fixture.connect_file().query_one(
        "SELECT staging_json FROM yichen_local_files.staging WHERE operation_id=$1", &[&operation]).unwrap().get(0)
}
fn stage_path(fixture: &fixture::Fixture, root: &RootBinding, operation: &str) -> PathBuf {
    let value = binding(fixture, operation);
    let path = fixture.files.join(std::ffi::OsString::from_wide(&root.private_control.as_ref().unwrap().name_utf16))
        .join(value["stage_name"].as_str().unwrap());
    assert!(path.starts_with(&fixture.files));
    path
}
fn stages(fixture: &fixture::Fixture) -> i64 {
    fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.staging", &[]).unwrap().get(0)
}
fn lifecycle_json(r: &ReceiverRetirementReceipt) -> serde_json::Value {
    serde_json::json!({"operation":r.original_operation_id,"stage":r.staging_id,"state":r.state,
        "first_loss":r.first_disconnected_at_unix_ms,"manual_pause":r.manually_paused,
        "revision":r.lifecycle_revision,"retirement_operation":r.retirement_operation_id,"receipt":r.receipt})
}

struct NativeReceiveIntent {
    original: DownloadPreparationSource,
    operation: String,
    staging: String,
    connection: Mutex<NativeReceiverConnectionState>,
}
impl NativeReceiveIntent {
    fn new(source: &DownloadPreparationSource, operation: &str, staging: &str) -> Self {
        Self { original: source.clone(), operation: operation.into(), staging: staging.into(),
            connection: Mutex::new(NativeReceiverConnectionState::Disconnected) }
    }
}
impl UnfinishedReceiverRetirementAuthority for NativeReceiveIntent {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        let connection = self.connection.lock().unwrap();
        if expected.download_source.as_ref() != Some(&self.original) || expected.upload_source.is_some()
            || expected.original_operation_id != self.operation || expected.staging_id != self.staging {
            return Err(FileError::Denied);
        }
        decision(&ReceiverRetirementEvidence::NativeDownload { source: self.original.clone(), connection: *connection })
    }
}
struct ExpiredHostTask {
    journal: Arc<PostgresTransferStore>,
    identity: UnifiedTransferIdentity,
    original: UploadPreparationSource,
    idle: Mutex<()>,
}
impl UnfinishedReceiverRetirementAuthority for ExpiredHostTask {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        // No resource callback is started in this adapter. This gate verifies
        // real journal facts, not Desktop's separate range-idle implementation.
        let _idle = self.idle.lock().unwrap();
        let task = self.journal.canonical_task(&self.identity).unwrap().ok_or(FileError::NotFound)?;
        if task.progress.state != UnifiedTransferState::Failed
            || task.terminal_reason != Some(CanonicalTransferTerminalReason::DisconnectedExpired)
            || task.receiver_acceptance.is_some() || task.receipt.is_some()
            || task.actor != self.original.actor || task.request_sha256 != self.original.request_sha256
            || expected.descriptor.as_ref() != Some(&task.descriptor)
            || expected.staging_id != task.staging_id || expected.upload_source.as_ref() != Some(&self.original) {
            return Err(FileError::Denied);
        }
        let evidence = HostExpiredReceiverEvidence::from_trusted_expired_task(task.descriptor, task.actor,
            task.staging_id, task.request_sha256, task.revision,
            task.disconnected_at_unix_ms.ok_or(FileError::Denied)?, task.last_activity_at_unix_ms)?;
        decision(&ReceiverRetirementEvidence::HostUpload(evidence))
    }
}
struct SourceGuard {
    held: Mutex<LocalFileTransferSource>,
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
}
impl AuthorizationGuard for SourceGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if *context != self.context || *descriptor != self.descriptor { return Err(CoreError::AuthorizationDenied); }
        let actual = self.held.lock().unwrap().describe()?;
        if actual.object != descriptor.source || actual.total_bytes != descriptor.total_bytes {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}
struct RollbackMetadata(postgres::Client);
impl RollbackMetadata {
    fn prepared(fixture: &fixture::Fixture, operation: &str) -> Self {
        let mut client = fixture.connect_file();
        client.batch_execute(&format!("CREATE FUNCTION yichen_local_files.fixture_lifecycle_rollback() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='{operation}' AND NEW.preparation_state='prepared' THEN RAISE EXCEPTION 'owned create completed before metadata rejection'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_lifecycle_rollback BEFORE UPDATE ON yichen_local_files.staging FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_lifecycle_rollback();")).unwrap();
        Self(client)
    }
    fn deleted_receipt(fixture: &fixture::Fixture) -> Self {
        let mut client = fixture.connect_file();
        client.batch_execute("CREATE FUNCTION yichen_local_files.fixture_lifecycle_rollback() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.state='applied' AND NEW.intent_json ? 'receiver_retirement' THEN RAISE EXCEPTION 'owned delete completed before receipt rejection'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_lifecycle_rollback BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_lifecycle_rollback();").unwrap();
        Self(client)
    }
}
impl Drop for RollbackMetadata {
    fn drop(&mut self) {
        let _ = self.0.batch_execute("DROP TRIGGER IF EXISTS fixture_lifecycle_rollback ON yichen_local_files.staging; DROP TRIGGER IF EXISTS fixture_lifecycle_rollback ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.fixture_lifecycle_rollback();");
    }
}
fn upload_source(real: &authorization::RealAuthorization, operation: &str,
    request: &TransferEnqueueRequest, object: &TransferObjectRef, size: u64) -> UploadPreparationSource {
    request.validate().unwrap();
    UploadPreparationSource { identity: identity(&real.workspace, operation), actor: context(real).actor,
        source: object.clone(), total_bytes: size, chunk_bytes: request.chunk_bytes,
        expected_sha256: None, request_sha256: sha(&serde_json::to_vec(request).unwrap()) }
}
fn upload_request(operation: &str, parent: &LocalFileEntryView, name: &str,
    object: &TransferObjectRef, size: u64) -> TransferEnqueueRequest {
    TransferEnqueueRequest { operation_id: operation.into(), resource: TransferResourceRequest::FileUpload {
        parent_ref: parent.entry_ref.clone(), name: name.into(), overwrite: None, source: object.clone(), total_bytes: size }, chunk_bytes: 65536 }
}
fn descriptor(source: &UploadPreparationSource, sink: &LocalFileTransferSink) -> UnifiedTransferDescriptor {
    let descriptor = UnifiedTransferDescriptor { identity: source.identity.clone(), direction: TransferDirection::Upload,
        source: source.source.clone(), sink: sink.sink_object().clone(), total_bytes: source.total_bytes,
        chunk_bytes: source.chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: source.expected_sha256.clone() };
    descriptor.validate().unwrap(); descriptor
}
fn expire(journal: &PostgresTransferStore, descriptor: &UnifiedTransferDescriptor, source: &UploadPreparationSource,
    staging: &str) {
    let context = AuthenticatedTransferContext { source_id: source.identity.source_id.clone(), actor: source.actor.clone(),
        session_binding: "4".repeat(32), connection_epoch: 1 };
    let checkpoint = TransferResumeState { descriptor: descriptor.clone(), actor: source.actor.clone(), staging_id: staging.into(),
        state: UnifiedTransferState::Queued, verified_chunks: vec![], verified_sha256: None,
        expires_at_unix_ms: 2 * DISCONNECTION_RETENTION_MS };
    checkpoint.validate().unwrap();
    let task = journal.create_canonical_task(&checkpoint, &context, &source.request_sha256, None,
        TaskVisibility::Shared, Some("Owned lifecycle fixture"), 600).unwrap();
    let lost = journal.disconnect_canonical_task(&task.descriptor.identity, &task.actor, task.revision, 700, 700).unwrap();
    assert!(journal.expire_disconnected_canonical_task(&lost.descriptor.identity, &lost.actor, lost.revision,
        699 + DISCONNECTION_RETENTION_MS).is_err());
    let expired = journal.expire_disconnected_canonical_task(&lost.descriptor.identity, &lost.actor, lost.revision,
        700 + DISCONNECTION_RETENTION_MS).unwrap();
    assert_eq!(expired.terminal_reason, Some(CanonicalTransferTerminalReason::DisconnectedExpired));
}
fn download_selection(real: &authorization::RealAuthorization, entry: &LocalFileEntryView) -> DownloadPreparationSource {
    DownloadPreparationSource { source_id: real.workspace.clone(), actor: context(real).actor,
        entry_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), total_bytes: entry.byte_length.unwrap() }
}
fn stop_manager(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u64) {
    let lifetime = manager.native_lifecycle();
    lifetime.request_stop();
    let started = Instant::now();
    assert!(lifetime.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    let exit_us = started.elapsed().as_micros() as u64;
    assert!(lifetime.actual_exit());
    drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifetime.snapshot().is_some_and(|s| s.host_io_threads != 0 || s.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "normal owned host threads did not finish after last client Drop");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifetime, exit_us)
}
fn thread_counts(lifetime: &LocalFileNativeLifecycle) -> serde_json::Value {
    let actual = lifetime.snapshot().unwrap();
    serde_json::json!({"io":actual.host_io_threads,"supervisor":actual.host_supervisor_threads})
}
fn guarded_effect_states(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    root: &RootBinding, selection: &DownloadPreparationSource) {
    for state in ["prepared", "effect_started", "backup_moved", "reconcile_required"] {
        let operation = format!("guard-{state}");
        let sink = manager.prepare_selected_download_receiver_durable(owner, &fixture.files, &format!("{operation}.bin"),
            &operation, selection, FileTransferLimits::default(), 1100).unwrap();
        let staging = sink.staging_id().to_owned();
        let path = stage_path(fixture, root, &operation);
        let authority = NativeReceiveIntent::new(selection, &operation, &staging);
        let loss = manager.observe_receiver_connection(owner, &operation, &staging, &authority, 1200).unwrap();
        drop(sink); wait_writer_release(&path);
        // Isolated persisted-state fixtures exercise the actual stage CAS's
        // exclusion. These do not claim a new interrupted overwrite experiment.
        let payload = serde_json::json!({"fixture_effect_state":state});
        let actor = binding(fixture, &operation)["owner_binding"].as_str().unwrap().to_owned();
        fixture.connect_file().execute("INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state) VALUES($1,$2,$3,$4,$5)",
            &[&actor, &operation, &sha(&serde_json::to_vec(&payload).unwrap()), &payload, &state]).unwrap();
        assert!(matches!(manager.retire_unfinished_receiver(owner, &operation, &staging, &authority,
            loss.first_disconnected_at_unix_ms.unwrap() + DISCONNECTION_RETENTION_MS + 1000), Err(FileError::Conflict)));
        assert!(path.exists());
        let unchanged = manager.lookup_receiver_retirement(owner, &operation, &staging).unwrap();
        assert_eq!(unchanged.state, DownloadPreparationState::Prepared);
        assert!(unchanged.retirement_operation_id.is_none());
    }
}
fn wrong_birth_is_not_deleted(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    root: &RootBinding, selection: &DownloadPreparationSource) {
    let sink = manager.prepare_selected_download_receiver_durable(owner, &fixture.files, "wrong-birth.bin",
        "wrong-birth", selection, FileTransferLimits::default(), 1300).unwrap();
    let staging = sink.staging_id().to_owned(); let path = stage_path(fixture, root, "wrong-birth");
    let authority = NativeReceiveIntent::new(selection, "wrong-birth", &staging);
    let loss = manager.observe_receiver_connection(owner, "wrong-birth", &staging, &authority, 1400).unwrap();
    drop(sink); wait_writer_release(&path);
    let mut changed = binding(fixture, "wrong-birth");
    changed["stage_creation_time"] = serde_json::json!(changed["stage_creation_time"].as_i64().unwrap() + 1);
    fixture.connect_file().execute("UPDATE yichen_local_files.staging SET staging_json=$1 WHERE staging_id=$2", &[&changed, &staging]).unwrap();
    assert!(matches!(manager.retire_unfinished_receiver(owner, "wrong-birth", &staging, &authority,
        loss.first_disconnected_at_unix_ms.unwrap() + DISCONNECTION_RETENTION_MS + 1000), Err(FileError::Conflict)));
    let preserved = manager.lookup_receiver_retirement(owner, "wrong-birth", &staging).unwrap();
    assert_eq!(preserved.state, DownloadPreparationState::Retired);
    assert!(preserved.retirement_operation_id.is_some() && preserved.receipt.is_none());
    assert!(path.exists(), "not even an exact name and file ID permit a different birth");
}
fn archive_quota(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    root: &RootBinding, selection: &DownloadPreparationSource, completed_stage: &str) -> i64 {
    let mut sql = fixture.connect_file();
    let actor: String = sql.query_one("SELECT actor_binding FROM yichen_local_files.staging WHERE staging_id=$1",
        &[&completed_stage]).unwrap().get(0);
    let before: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_state IS NOT NULL AND NOT preparation_completed",
        &[&actor]).unwrap().get(0);
    let archived_before: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_completed",
        &[&actor]).unwrap().get(0);
    // 256 archived metadata rows reuse one actual completed zero-byte result.
    // They are budget-classification fixtures, not 256 created physical files.
    sql.execute("INSERT INTO yichen_local_files.staging(staging_id,actor_binding,root_id,descriptor_json,staging_json,operation_id,preparation_json,preparation_state,preparation_updated_at,preparation_completed) SELECT md5('fixture-archive-stage-'||g),s.actor_binding,s.root_id,s.descriptor_json,s.staging_json,'fixture-archive-op-'||g,s.preparation_json,s.preparation_state,s.preparation_updated_at,true FROM yichen_local_files.staging s CROSS JOIN generate_series(1,256) g WHERE s.staging_id=$1", &[&completed_stage]).unwrap();
    let live: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_state IS NOT NULL AND NOT preparation_completed",
        &[&actor]).unwrap().get(0);
    assert_eq!(before, live);
    let sink = manager.prepare_selected_download_receiver_durable(owner, &fixture.files, "after-archive.bin",
        "after-archive", selection, FileTransferLimits::default(), 1500).unwrap();
    let path = stage_path(fixture, root, "after-archive");
    drop(sink); wait_writer_release(&path);
    assert_eq!(sql.query_one("SELECT count(*) FROM yichen_local_files.staging WHERE actor_binding=$1 AND preparation_completed",
        &[&actor]).unwrap().get::<_, i64>(0), archived_before + 256);
    256
}
fn commit_retirement_race(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    remote: &TrustedFileActor, real: &authorization::RealAuthorization, root: &RootBinding,
    empty_entry: &LocalFileEntryView, selection: &DownloadPreparationSource) -> serde_json::Value {
    let operation = "commit-retirement-race";
    let mut sink = manager.prepare_selected_download_receiver_durable(owner, &fixture.files, "race-result.bin",
        operation, selection, FileTransferLimits::default(), 1600).unwrap();
    let staging = sink.staging_id().to_owned(); let path = stage_path(fixture, root, operation);
    let source = manager.transfer_source(remote, &empty_entry.entry_ref, &empty_entry.revision,
        FileTransferLimits::default(), 1601).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: identity(&real.workspace, operation), direction: TransferDirection::Download,
        source: source.describe().unwrap().object, sink: sink.sink_object().clone(), total_bytes: 0,
        chunk_bytes: 65536, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha(&[])) };
    descriptor.validate().unwrap();
    let guard = Arc::new(SourceGuard { held: Mutex::new(source), context: context(real), descriptor: descriptor.clone() });
    sink.bind_download_descriptor(&descriptor, &context(real), guard.clone()).unwrap();
    let authority = NativeReceiveIntent::new(selection, operation, &staging);
    let loss = manager.observe_receiver_connection(owner, operation, &staging, &authority, 1700).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let commit_barrier = barrier.clone(); let commit_staging = staging.clone(); let current = context(real);
    let handle = std::thread::spawn(move || {
        commit_barrier.wait();
        sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &commit_staging,
            sha256: descriptor.expected_sha256.as_deref().unwrap() }, &current, guard.as_ref())
    });
    barrier.wait();
    let retiring = manager.retire_unfinished_receiver(owner, operation, &staging, &authority,
        loss.first_disconnected_at_unix_ms.unwrap() + DISCONNECTION_RETENTION_MS + 1000);
    let committed = handle.join().unwrap();
    let state = manager.lookup_receiver_retirement(owner, operation, &staging).unwrap();
    if state.state == DownloadPreparationState::Retired {
        assert!(committed.is_err(), "retirement CAS won: original commit cannot also publish");
        assert!(!fixture.files.join("race-result.bin").exists());
        if retiring.is_err() { wait_writer_release(&path); }
        let finished = manager.retire_unfinished_receiver(owner, operation, &staging, &authority,
            loss.first_disconnected_at_unix_ms.unwrap() + DISCONNECTION_RETENTION_MS + 2000).unwrap();
        assert_eq!(finished.receipt.as_ref().unwrap().state, LocalFileEffectState::Applied);
        serde_json::json!({"winner":"retirement","state":lifecycle_json(&finished)})
    } else {
        assert!(matches!(retiring, Err(FileError::Conflict)), "commit intake won the same stage CAS");
        let receipt = committed.unwrap();
        assert_eq!(manager.lookup_effect(owner, operation).unwrap().unwrap().state, LocalFileEffectState::Applied);
        assert!(state.retirement_operation_id.is_none());
        assert_eq!(fs::metadata(fixture.files.join("race-result.bin")).unwrap().len(), 0);
        serde_json::json!({"winner":"commit","receipt":receipt})
    }
}

#[test]
#[ignore = "normal proto5 worker + isolated A1/PG, bounded synthetic staging and controlled metadata rollback"]
fn original_upload_preparation_and_exact_offline_receiver_retirement() {
    let mut fixture = fixture::Fixture::for_receiver_lifecycle();
    fs::write(fixture.files.join("empty-source.bin"), []).unwrap();
    let real = fixture.authorization.clone();
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal same-version worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), real.clone(), fixture.binding(),
        FileWorkerConfig::production(executable.clone())).unwrap());
    *real.manager.lock().unwrap() = Arc::downgrade(&manager);
    let owner = local_actor(&real); let remote = member(&real); let limits = FileTransferLimits::default();
    manager.configure_root(&owner, "configure", "root", &fixture.connected(), false, None, false).unwrap();
    let private = manager.configure_private_control(&owner, "private", "root").unwrap();
    let root = manager.configure_root(&owner, "publish", "root", &fixture.connected(), true, Some(private.security_generation), false).unwrap();
    real.permit_root(&root);
    let parent = manager.enter_root(&remote, "root", 500).unwrap();
    let native_parent = manager.enter_root(&owner, "root", 500).unwrap();
    let journal = Arc::new(PostgresTransferStore::new(fixture.connect_file()));
    let source_entry = entry(&manager, &remote, "body.bin", 500);
    let held_source = manager.transfer_source(&remote, &source_entry.entry_ref, &source_entry.revision, limits, 502).unwrap();
    let actual_source = held_source.describe().unwrap();
    let request = upload_request("upload-original", &parent, "never-published.bin", &actual_source.object, 8);
    let source = upload_source(&real, "upload-original", &request, &actual_source.object, 8);
    let started = Instant::now();
    let before = stages(&fixture);
    manager.qualify_upload_preparation(&remote, &parent.entry_ref, "never-published.bin", None, 8, limits, 503).unwrap();
    assert_eq!(stages(&fixture), before, "qualification does not create a preparation or native stage");
    real.set_member_policy(ServerAuthorizationSnapshot::default(), "lifecycle-qualify-deny");
    assert!(matches!(manager.qualify_upload_preparation(&remote, &parent.entry_ref, "denied.bin", None, 8, limits, 504), Err(FileError::Denied)));
    assert_eq!(stages(&fixture), before);
    real.set_member_policy(real.grant.lock().unwrap().clone(), "lifecycle-qualify-restore");
    journal.claim_canonical_intake(&source.identity, &source.actor, &source.request_sha256).unwrap();
    let mut changed = source.clone(); changed.request_sha256 = "b".repeat(64);
    assert!(journal.claim_canonical_intake(&changed.identity, &changed.actor, &changed.request_sha256).is_err());
    let changed_actor = TransferActor::ServerMember { member_id: "different-member".into(), device_id: real.device.clone() };
    assert!(journal.claim_canonical_intake(&source.identity, &changed_actor, &source.request_sha256).is_err());
    let mut upload = manager.prepare_upload_receiver(&remote, &parent.entry_ref, "never-published.bin", None,
        "upload-original", &source, limits, 505).unwrap();
    let prepared = manager.lookup_upload_preparation(&remote, "upload-original").unwrap();
    let upload_stage = prepared.staging_id.clone();
    assert_eq!(prepared.state, DownloadPreparationState::Prepared);
    assert!(prepared.descriptor.is_none());
    let path = stage_path(&fixture, &root, "upload-original");
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    let desc = descriptor(&source, &upload);
    assert!(upload.write_chunk(&desc, &upload_stage, 0, &[1;8]).is_err(), "no bytes before full descriptor CAS");
    assert!(matches!(manager.prepare_upload_receiver(&remote, &parent.entry_ref, "never-published.bin", None,
        "upload-original", &changed, limits, 506), Err(FileError::Conflict)));
    assert!(matches!(manager.prepare_upload_receiver(&remote, &parent.entry_ref, "changed-name.bin", None,
        "upload-original", &source, limits, 506), Err(FileError::Conflict)));
    let mut wrong_object = source.clone(); wrong_object.source.version = "different-version".into();
    assert!(matches!(manager.reopen_upload_preparation(&remote, "upload-original", &wrong_object), Err(FileError::Conflict)));
    assert!(matches!(manager.reopen_upload_preparation(&remote, "upload-original", &source), Err(FileError::Conflict)));
    assert!(matches!(manager.mutate(&remote, &LocalFileMutationRequest { operation_id: "upload-original".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: parent.entry_ref.clone(), name: "op-alias.bin".into() } },
        507), Err(FileError::Conflict)));
    drop(upload); wait_writer_release(&path);
    upload = manager.reopen_upload_preparation(&remote, "upload-original", &source).unwrap();
    assert_eq!(upload.staging_id(), upload_stage);
    upload.bind_descriptor(&desc).unwrap();
    drop(upload); wait_writer_release(&path);
    let bound = manager.lookup_upload_preparation(&remote, "upload-original").unwrap();
    assert_eq!(bound.state, DownloadPreparationState::Bound);
    assert_eq!(bound.descriptor.as_ref(), Some(&desc));
    assert!(matches!(manager.reopen_upload_preparation(&remote, "upload-original", &source), Err(FileError::Conflict)));
    let upload = manager.resume_transfer_sink(&remote, &upload_stage, &desc).unwrap();
    expire(&journal, &desc, &source, &upload_stage);
    let host = ExpiredHostTask { journal: journal.clone(), identity: source.identity.clone(), original: source.clone(), idle: Mutex::new(()) };
    real.set_member_policy(ServerAuthorizationSnapshot::default(), "lifecycle-revoke-member");
    assert!(matches!(manager.retire_unfinished_receiver(&remote, "upload-original", &upload_stage, &host,
        DISCONNECTION_RETENTION_MS + 2000), Err(FileError::Denied)));
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "upload-original", &upload_stage, &host,
        DISCONNECTION_RETENTION_MS + 2000), Err(FileError::Conflict)), "live native writer refuses before effect dispatch");
    let retired = manager.lookup_receiver_retirement(&owner, "upload-original", &upload_stage).unwrap();
    assert_eq!(retired.state, DownloadPreparationState::Retired);
    assert!(retired.retirement_operation_id.is_some() && retired.receipt.is_none());
    assert!(fs::metadata(&path).is_ok());
    let empty_queue: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effect_queue WHERE operation_id=$1",
        &[&retired.retirement_operation_id.as_ref().unwrap()]).unwrap().get(0);
    assert_eq!(empty_queue, 0);
    drop(upload); wait_writer_release(&path);
    let retired_done = manager.retire_unfinished_receiver(&owner, "upload-original", &upload_stage, &host,
        DISCONNECTION_RETENTION_MS + 2100).unwrap();
    assert_eq!(retired_done.retirement_operation_id, retired.retirement_operation_id);
    assert_eq!(retired_done.receipt.as_ref().unwrap().state, LocalFileEffectState::Applied);
    assert!(!path.exists() && !fixture.files.join("never-published.bin").exists());
    assert!(manager.lookup_effect(&remote, "upload-original").unwrap().is_none(), "retirement does not counterfeit original commit");
    real.set_member_policy(real.grant.lock().unwrap().clone(), "lifecycle-member-restore");
    assert!(matches!(manager.resume_transfer_sink(&remote, &upload_stage, &desc), Err(FileError::Conflict)));

    // Local, unbound zero-byte preparation needs no online Host to age out.
    let empty_entry = entry(&manager, &remote, "empty-source.bin", 600);
    let selection = download_selection(&real, &empty_entry);
    let zero = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files, "zero-never.bin",
        "offline-zero", &selection, limits, 602).unwrap();
    let zero_id = zero.staging_id().to_owned(); let zero_path = stage_path(&fixture, &root, "offline-zero");
    let intent = NativeReceiveIntent::new(&selection, "offline-zero", &zero_id);
    let first = manager.observe_receiver_connection(&owner, "offline-zero", &zero_id, &intent, 1000).unwrap();
    let first_at = first.first_disconnected_at_unix_ms.unwrap();
    *intent.connection.lock().unwrap() = NativeReceiverConnectionState::Recovering;
    let recovering = manager.observe_receiver_connection(&owner, "offline-zero", &zero_id, &intent, 2000).unwrap();
    assert_eq!(recovering.first_disconnected_at_unix_ms, Some(first_at));
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "offline-zero", &zero_id, &intent,
        first_at + DISCONNECTION_RETENTION_MS + 1000), Err(FileError::Conflict)));
    *intent.connection.lock().unwrap() = NativeReceiverConnectionState::ManuallyPaused;
    let paused = manager.observe_receiver_connection(&owner, "offline-zero", &zero_id, &intent, 3000).unwrap();
    assert!(paused.manually_paused && paused.first_disconnected_at_unix_ms.is_none());
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "offline-zero", &zero_id, &intent,
        DISCONNECTION_RETENTION_MS + 4000), Err(FileError::Conflict)));
    assert!(zero_path.exists());
    *intent.connection.lock().unwrap() = NativeReceiverConnectionState::Disconnected;
    let loss = manager.observe_receiver_connection(&owner, "offline-zero", &zero_id, &intent, 4000).unwrap();
    let loss_at = loss.first_disconnected_at_unix_ms.unwrap();
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "offline-zero", &zero_id, &intent,
        loss_at + DISCONNECTION_RETENTION_MS - 1000), Err(FileError::Conflict)));
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "offline-zero", &zero_id, &intent,
        loss_at + DISCONNECTION_RETENTION_MS + 1000), Err(FileError::Conflict)));
    assert!(matches!(manager.reopen_download_preparation(&owner, "offline-zero", &selection), Err(FileError::Conflict)));
    drop(zero); wait_writer_release(&zero_path);
    let zero_done = manager.retire_unfinished_receiver(&owner, "offline-zero", &zero_id, &intent,
        loss_at + DISCONNECTION_RETENTION_MS + 2000).unwrap();
    assert_eq!(zero_done.receipt.as_ref().unwrap().state, LocalFileEffectState::Applied);
    assert!(!zero_path.exists());

    let deleted = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files, "unknown-delete.bin",
        "unknown-delete", &selection, limits, 700).unwrap();
    let delete_id = deleted.staging_id().to_owned(); let delete_path = stage_path(&fixture, &root, "unknown-delete");
    let delete_intent = NativeReceiveIntent::new(&selection, "unknown-delete", &delete_id);
    let lost = manager.observe_receiver_connection(&owner, "unknown-delete", &delete_id, &delete_intent, 5000).unwrap();
    drop(deleted); wait_writer_release(&delete_path);
    let refusal = RollbackMetadata::deleted_receipt(&fixture);
    assert!(manager.retire_unfinished_receiver(&owner, "unknown-delete", &delete_id, &delete_intent,
        lost.first_disconnected_at_unix_ms.unwrap() + DISCONNECTION_RETENTION_MS + 1000).is_err());
    drop(refusal);
    assert!(!delete_path.exists(), "actual exact delete preceded metadata receipt rollback");
    let unknown_delete = manager.lookup_receiver_retirement(&owner, "unknown-delete", &delete_id).unwrap();
    assert_eq!(unknown_delete.state, DownloadPreparationState::Retired);
    assert_eq!(unknown_delete.receipt.as_ref().unwrap().state, LocalFileEffectState::ReconcileRequired);
    let recovered_unknown = manager.retire_unfinished_receiver(&owner, "unknown-delete", &delete_id, &delete_intent,
        DISCONNECTION_RETENTION_MS + 8000).unwrap();
    assert_eq!(recovered_unknown.receipt.as_ref().unwrap().state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(manager.lookup_receiver_retirement(&owner, "unknown-delete", &delete_id).unwrap().retirement_operation_id,
        unknown_delete.retirement_operation_id);

    let unknown_request = upload_request("unknown-create", &parent, "unknown-create.bin", &actual_source.object, 8);
    let unknown_source = upload_source(&real, "unknown-create", &unknown_request, &actual_source.object, 8);
    journal.claim_canonical_intake(&unknown_source.identity, &unknown_source.actor, &unknown_source.request_sha256).unwrap();
    let rollback = RollbackMetadata::prepared(&fixture, "unknown-create");
    assert!(matches!(manager.prepare_upload_receiver(&remote, &parent.entry_ref, "unknown-create.bin", None,
        "unknown-create", &unknown_source, limits, 800), Err(FileError::IntakeUncertain)));
    drop(rollback);
    let unknown_create = manager.lookup_upload_preparation(&remote, "unknown-create").unwrap();
    assert_eq!(unknown_create.state, DownloadPreparationState::Preparing);
    assert!(unknown_create.sink_object.is_none());
    assert!(matches!(manager.reopen_upload_preparation(&remote, "unknown-create", &unknown_source), Err(FileError::EffectUncertain)));
    assert!(matches!(manager.prepare_upload_receiver(&remote, &parent.entry_ref, "unknown-create.bin", None,
        "unknown-create", &unknown_source, limits, 801), Err(FileError::EffectUncertain)));
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "unknown-create", &unknown_create.staging_id,
        &host, DISCONNECTION_RETENTION_MS + 10000), Err(FileError::EffectUncertain)));
    let raw_unknown: serde_json::Value = fixture.connect_file().query_one(
        "SELECT preparation_json FROM yichen_local_files.staging WHERE operation_id='unknown-create'", &[]).unwrap().get(0);
    let unknown_path = fixture.files.join(std::ffi::OsString::from_wide(&root.private_control.as_ref().unwrap().name_utf16))
        .join(raw_unknown["stage_name"].as_str().unwrap());
    assert!(unknown_path.exists(), "unknown native-create evidence is not guessed or retired");

    let empty_source = manager.transfer_source(&remote, &empty_entry.entry_ref, &empty_entry.revision, limits, 900).unwrap();
    let empty_object = empty_source.describe().unwrap();
    let mut complete = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files, "completed-empty.bin",
        "completed-empty", &selection, limits, 901).unwrap();
    let complete_id = complete.staging_id().to_owned();
    let complete_descriptor = UnifiedTransferDescriptor { identity: identity(&real.workspace, "completed-empty"),
        direction: TransferDirection::Download, source: empty_object.object, sink: complete.sink_object().clone(),
        total_bytes: 0, chunk_bytes: 65536, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha(&[])) };
    complete_descriptor.validate().unwrap();
    let guard = Arc::new(SourceGuard { held: Mutex::new(empty_source), context: context(&real), descriptor: complete_descriptor.clone() });
    complete.bind_download_descriptor(&complete_descriptor, &context(&real), guard.clone()).unwrap();
    let complete_receipt = complete.commit(CommitRequest { descriptor: &complete_descriptor, staging_id: &complete_id,
        sha256: complete_descriptor.expected_sha256.as_deref().unwrap() }, &context(&real), guard.as_ref()).unwrap();
    drop(complete); drop(guard);
    assert_eq!(fs::metadata(fixture.files.join("completed-empty.bin")).unwrap().len(), 0);
    let completed_intent = NativeReceiveIntent::new(&selection, "completed-empty", &complete_id);
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "completed-empty", &complete_id, &completed_intent,
        DISCONNECTION_RETENTION_MS + 20000), Err(FileError::Conflict)));
    let completed: bool = fixture.connect_file().query_one("SELECT preparation_completed FROM yichen_local_files.staging WHERE staging_id=$1",
        &[&complete_id]).unwrap().get(0);
    assert!(completed, "preserved original completion facts stop consuming live preparation budget");

    let later = manager.mutate(&owner, &LocalFileMutationRequest { operation_id: "after-unknown-retirement".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: native_parent.entry_ref.clone(), name: "later.bin".into() } }, 1000).unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    assert!(later.accepted_sequence > unknown_delete.receipt.as_ref().unwrap().accepted_sequence);
    assert_eq!(fs::metadata(fixture.files.join("body.bin")).unwrap().len(), 8);
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner, &fixture.files, "effect-op-alias.bin",
        "after-unknown-retirement", &selection, limits, 1001), Err(FileError::Conflict)));
    guarded_effect_states(&fixture, &manager, &owner, &root, &selection);
    wrong_birth_is_not_deleted(&fixture, &manager, &owner, &root, &selection);
    let archived_metadata = archive_quota(&fixture, &manager, &owner, &root, &selection, &complete_id);
    let race = commit_retirement_race(&fixture, &manager, &owner, &remote, &real, &root, &empty_entry, &selection);

    // Confirmed claim + frozen proof but no canonical row. Restarting the file
    // owner must recover the original descriptor, not the expired RAM ref.
    let receiver = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "receiver-original".into(),
        version: "selected-parent".into(), binding_generation: 1 };
    let proof_descriptor = UnifiedTransferDescriptor { identity: identity(&real.workspace, "proof-before-canonical"),
        direction: TransferDirection::Download, source: actual_source.object.clone(), sink: receiver.clone(), total_bytes: 8,
        chunk_bytes: 65536, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let proof_request = TransferEnqueueRequest { operation_id: "proof-before-canonical".into(),
        resource: TransferResourceRequest::FileDownload { entry_ref: source_entry.entry_ref.clone(), expected_revision: source_entry.revision.clone(),
            receiver: TransferReceiverIntent { preparation_id: "receiver-original".into(), device_id: real.device.clone(),
                storage_owner: real.owner_person.clone(), destination: receiver } }, chunk_bytes: 65536 };
    proof_request.validate().unwrap();
    let proof_sha = sha(&serde_json::to_vec(&proof_request).unwrap());
    journal.claim_canonical_intake(&proof_descriptor.identity, &context(&real).actor, &proof_sha).unwrap();
    let proof = held_source.register_published_source_checkpoint(&context(&real), &proof_descriptor, &proof_sha, 1000).unwrap();
    assert!(journal.canonical_task(&proof_descriptor.identity).unwrap().is_none());
    let alias_descriptor = UnifiedTransferDescriptor { identity: source.identity.clone(), ..proof_descriptor.clone() };
    assert!(matches!(held_source.register_published_source_checkpoint(&context(&real), &alias_descriptor, &source.request_sha256, 1001), Err(FileError::Conflict)));
    let alias_request = upload_request("proof-before-canonical", &parent, "proof-alias.bin", &actual_source.object, 8);
    let alias_source = UploadPreparationSource { identity: proof_descriptor.identity.clone(),
        request_sha256: sha(&serde_json::to_vec(&alias_request).unwrap()), ..source.clone() };
    let stage_count = stages(&fixture);
    assert!(matches!(manager.prepare_upload_receiver(&remote, &parent.entry_ref, "proof-alias.bin", None,
        "proof-before-canonical", &alias_source, limits, 1002), Err(FileError::Conflict)));
    assert_eq!(stages(&fixture), stage_count);
    drop(held_source); drop(host);
    let (first_lifetime, first_exit_us) = stop_manager(manager);
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), real.clone(), fixture.binding(),
        FileWorkerConfig::production(executable)).unwrap());
    *real.manager.lock().unwrap() = Arc::downgrade(&manager);
    fixture.connect_a1().execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) SELECT $1,workspace_id,server_id,member_id,person_id,device_id,policy_generation,'active',100,100,idle_expires_at_unix_ms,expires_at_unix_ms FROM yichen_server.short_sessions WHERE session_id=$2",
        &[&"5".repeat(32), &"4".repeat(32)]).unwrap();
    let renewed = TrustedFileActor::ServerMember { workspace_id: real.workspace.clone(), session_id: "5".repeat(32),
        member_id: real.member.clone(), device_id: real.device.clone(), connection_epoch: 2 };
    let renewed_context = AuthenticatedTransferContext { session_binding: "5".repeat(32), connection_epoch: 2, ..context(&real) };
    assert!(matches!(manager.transfer_source(&renewed, &source_entry.entry_ref, &source_entry.revision, limits, 1003), Err(FileError::Denied)));
    let recovered = manager.lookup_published_source_preparation(&renewed, &renewed_context, &proof_descriptor.identity, &proof_sha).unwrap();
    assert_eq!(recovered.descriptor(), proof.descriptor());
    assert!(matches!(manager.lookup_published_source_preparation(&renewed, &renewed_context, &proof_descriptor.identity, &"c".repeat(64)), Err(FileError::Conflict)));
    let mut changed_identity = proof_descriptor.identity.clone(); changed_identity.transfer_id = "changed-transfer".into();
    assert!(matches!(manager.lookup_published_source_preparation(&renewed, &renewed_context, &changed_identity, &proof_sha), Err(FileError::Conflict)));
    real.set_member_policy(ServerAuthorizationSnapshot::default(), "lifecycle-proof-deny");
    assert!(matches!(manager.lookup_published_source_preparation(&renewed, &renewed_context, &proof_descriptor.identity, &proof_sha), Err(FileError::Denied)));
    real.set_member_policy(real.grant.lock().unwrap().clone(), "lifecycle-proof-restore");
    let wrong_device = TrustedFileActor::ServerMember { workspace_id: real.workspace.clone(), session_id: "5".repeat(32),
        member_id: real.member.clone(), device_id: "7".repeat(32), connection_epoch: 2 };
    let wrong_context = AuthenticatedTransferContext { actor: TransferActor::ServerMember { member_id: real.member.clone(), device_id: "7".repeat(32) }, ..renewed_context.clone() };
    assert!(matches!(manager.lookup_published_source_preparation(&wrong_device, &wrong_context, &proof_descriptor.identity, &proof_sha), Err(FileError::NotFound)));
    let mut restored = manager.reopen_published_file_source(&renewed, &renewed_context, &recovered, limits, 1004).unwrap();
    assert_eq!(restored.describe().unwrap().object, proof_descriptor.source);
    assert_eq!(restored.read_chunk(&proof_descriptor.source, 0, 8).unwrap(), fs::read(fixture.files.join("body.bin")).unwrap());
    drop(restored);
    assert!(journal.canonical_task(&proof_descriptor.identity).unwrap().is_none());
    let source_proofs: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.native_source_preparations", &[]).unwrap().get(0);
    assert_eq!(source_proofs, 1);
    let (second_lifetime, second_exit_us) = stop_manager(manager);
    drop(journal);
    fixture.postgres.stop(StopReason::UserRequest).unwrap();
    assert!(!fixture.root.join("cluster/postmaster.pid").exists());
    fs::write(fixture.root.join("receiver-lifecycle-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "protocol":yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION,"normal_worker":true,"elapsed_us":started.elapsed().as_micros(),
        "upload_pre_bind_bytes":0,"immutable_request_sha":source.request_sha256,"original_stage":upload_stage,
        "host_expired":lifecycle_json(&retired_done),"offline_zero":lifecycle_json(&zero_done),
        "unknown_delete":lifecycle_json(&unknown_delete),"unknown_create_state":unknown_create.state,
        "unknown_create_preserved":unknown_path.exists(),"complete_zero":complete_receipt,"completed_not_live":completed,
        "archived_metadata_quota_rows":archived_metadata,"commit_retirement_race":race,
        "persisted_effect_state_exclusion":["prepared","effect_started","backup_moved","reconcile_required"],
        "wrong_birth_preserved":true,
        "later_fifo":later,"pre_canonical_proof_restored":recovered.descriptor(),"source_proofs":source_proofs,
        "first_actual_exit":first_lifetime.actual_exit(),"second_actual_exit":second_lifetime.actual_exit(),
        "pg_stopped_after_actual_worker_exit":true,"pre_canonical_recovered_current_session":true,
        "normal_exit_us":[first_exit_us,second_exit_us],"host_threads_after_drop":[thread_counts(&first_lifetime),thread_counts(&second_lifetime)],
        "scope":"actual original journal/A1/normal worker file-domain lifecycle; adapter is not Desktop range ownership; no signed Host/picker/UI/SMB or stress"
    })).unwrap()).unwrap();
}
