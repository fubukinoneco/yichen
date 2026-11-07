#![cfg(all(windows, feature = "worker-proof", feature = "read-diagnostics"))]
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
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
struct PhaseAuthorization {
    real: Arc<authorization::RealAuthorization>, sql: Mutex<postgres::Client>, mode: AtomicUsize,
    phase_calls: AtomicUsize, read_between_writes: AtomicUsize,
}
impl LocalFileAuthorizationPort for PhaseAuthorization {
    fn authorize(&self, a: &TrustedFileActor, t: &FileAuthorizationTarget, action: ServerFileAction) -> Result<FileAuthorizationStamp, FileError> {
        self.real.authorize(a, t, action)
    }
    fn action_snapshot(&self, a: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> { self.real.action_snapshot(a) }
    fn fenced_root_change(&self, a: &TrustedFileActor, published: bool, effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.real.fenced_root_change(a, published, effect)
    }
    fn fenced_effect(&self, a: &TrustedFileActor, checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)], effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        // Instrument only after the real state-S lease has returned. A policy
        // writer here would deadlock if production wrapped the complete file.
        let result = self.real.fenced_effect(a, checks, effect);
        self.phase_calls.fetch_add(1, Ordering::SeqCst);
        if let Ok(receipt) = &result {
            if receipt.state == LocalFileEffectState::EffectStarted {
                let phase = self.sql.lock().unwrap().query_opt("SELECT phase FROM yichen_local_files.overwrite_effects WHERE operation_id=$1", &[&receipt.operation_id]).unwrap()
                    .map(|row| row.get::<_, String>(0));
                let mode = self.mode.load(Ordering::SeqCst);
                if (mode == 1 && phase.as_deref() == Some("preparing")) || (mode == 2 && phase.as_deref() == Some("write_started")) {
                    self.mode.store(0, Ordering::SeqCst);
                    if mode == 2 {
                        let manager = self.real.manager.lock().unwrap().upgrade().unwrap();
                        let owner = local_actor(&self.real);
                        let root = manager.enter_root(&owner, "root", 500).unwrap();
                        manager.list(&owner, &LocalFileListRequest { directory_ref: root.entry_ref, cursor: None, page_size: 16 }, 501).unwrap();
                        self.read_between_writes.fetch_add(1, Ordering::SeqCst);
                    }
                    self.real.set_member_policy(ServerAuthorizationSnapshot::default(), &format!("revoke-{}", receipt.operation_id));
                }
            }
        }
        result
    }
}
struct Guard { context: AuthenticatedTransferContext, descriptor: UnifiedTransferDescriptor }
impl AuthorizationGuard for Guard {
    fn authorize(&self, c: &AuthenticatedTransferContext, d: &UnifiedTransferDescriptor, _: AuthorizationPoint) -> Result<(), CoreError> {
        if c == &self.context && d == &self.descriptor { Ok(()) } else { Err(CoreError::AuthorizationDenied) }
    }
}
fn root_page(manager: &LocalFileManager, actor: &TrustedFileActor) -> (LocalFileEntryView, LocalFileListPage) {
    let root = manager.enter_root(actor, "root", 500).unwrap();
    let page = manager.list(actor, &LocalFileListRequest { directory_ref: root.entry_ref.clone(), cursor: None, page_size: 64 }, 501).unwrap();
    (root, page)
}
fn prepare(manager: &Arc<LocalFileManager>, actor: &TrustedFileActor, authorization: &authorization::RealAuthorization,
    name: &str, operation: &str, bytes: &[u8]) -> (LocalFileTransferSink, UnifiedTransferDescriptor, Guard) {
    let (root, page) = root_page(manager, actor);
    let target = page.entries.iter().find(|entry| entry.display_name == name).unwrap();
    let source_entry = page.entries.iter().find(|entry| entry.display_name == "upload-source.bin").unwrap();
    let mut source = manager.transfer_source(actor, &source_entry.entry_ref, &source_entry.revision, FileTransferLimits::default(), 502).unwrap();
    let source_object = source.describe().unwrap().object;
    let mut sink = manager.prepare_transfer_sink(actor, &root.entry_ref, name, Some((&target.entry_ref, &target.revision)), operation,
        bytes.len() as u64, FileTransferLimits::default(), 502).unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity { protocol_version: 1, source_id: authorization.workspace.clone(), transfer_id: operation.into(), idempotency_key: operation.into() },
        direction: TransferDirection::Upload, source: source_object.clone(), sink: sink.sink_object().clone(), total_bytes: bytes.len() as u64,
        chunk_bytes: 1_048_576, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha(bytes)),
    };
    descriptor.validate().unwrap();
    sink.bind_descriptor(&descriptor).unwrap();
    let id = sink.staging_id().to_owned();
    for (index, expected) in bytes.chunks(1_048_576).enumerate() {
        let offset = index as u64 * 1_048_576;
        let actual = source.read_chunk(&source_object, offset, expected.len() as u32).unwrap();
        assert_eq!(actual, expected);
        sink.write_chunk(&descriptor, &id, offset, &actual).unwrap();
    }
    let context = AuthenticatedTransferContext { source_id: authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: authorization.member.clone(), device_id: authorization.device.clone() },
        session_binding: "4".repeat(32), connection_epoch: 1 };
    sink.qualify_resume(&descriptor, &id, &context).unwrap();
    (sink, descriptor.clone(), Guard { context, descriptor })
}
fn commit(sink: &mut LocalFileTransferSink, descriptor: &UnifiedTransferDescriptor, guard: &Guard) -> Result<TransferCommitReceipt, CoreError> {
    let staging = sink.staging_id().to_owned();
    sink.commit(CommitRequest { descriptor, staging_id: &staging, sha256: descriptor.expected_sha256.as_deref().unwrap() }, &guard.context, guard)
}
struct ReceiptRefusal(postgres::Client);
impl Drop for ReceiptRefusal {
    fn drop(&mut self) {
        let _ = self.0.batch_execute("DROP TRIGGER IF EXISTS fixture_overwrite_receipt_fail ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.fixture_overwrite_receipt_fail();");
    }
}

#[test]
#[ignore = "normal proto4 worker + isolated real A1/PG and owned synthetic files only"]
fn normal_worker_overwrite_phases_restore_receipt_fifo_and_exact_quarantine() {
    let fixture = fixture::Fixture::for_overwrite();
    let original = vec![0x51; 1_048_576 + 17];
    let replacement = vec![0x23; 1_048_576 + 31];
    for name in ["applied.bin", "restored.bin", "refused.bin", "unknown.bin"] { fs::write(fixture.files.join(name), &original).unwrap(); }
    fs::write(fixture.files.join("upload-source.bin"), &replacement).unwrap();
    let real = fixture.authorization.clone();
    let auth = Arc::new(PhaseAuthorization { real: real.clone(), sql: Mutex::new(fixture.connect_file()), mode: AtomicUsize::new(0),
        phase_calls: AtomicUsize::new(0), read_between_writes: AtomicUsize::new(0) });
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal same-version worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), auth.clone(), fixture.binding(), FileWorkerConfig::production(executable)).unwrap());
    *real.manager.lock().unwrap() = Arc::downgrade(&manager);
    let owner = local_actor(&real);
    let actor = member(&real);
    manager.configure_root(&owner, "configure", "root", &fixture.connected(), false, None, false).unwrap();
    let private = manager.configure_private_control(&owner, "private", "root").unwrap();
    let root = manager.configure_root(&owner, "publish", "root", &fixture.connected(), true, Some(private.security_generation), false).unwrap();
    real.permit_root(&root);
    let mut grant = real.grant.lock().unwrap().clone();
    grant.file_rules[0].allow.push(ServerFileAction::ModifyExisting);
    real.set_member_policy(grant.clone(), "grant-overwrite");
    let start = Instant::now();
    let (mut sink, descriptor, guard) = prepare(&manager, &actor, &real, "applied.bin", "applied-overwrite", &replacement);
    let receipt = commit(&mut sink, &descriptor, &guard).unwrap();
    assert_eq!(receipt.storage_owner, real.owner_person);
    assert_eq!(manager.lookup_effect(&actor, "applied-overwrite").unwrap().unwrap().state, LocalFileEffectState::Applied);
    assert_eq!(fs::read(fixture.files.join("applied.bin")).unwrap(), replacement);
    drop(sink);
    let applied_us = start.elapsed().as_micros();

    let (mut sink, descriptor, guard) = prepare(&manager, &actor, &real, "refused.bin", "refused-overwrite", &replacement);
    auth.mode.store(1, Ordering::SeqCst);
    assert_eq!(commit(&mut sink, &descriptor, &guard), Err(CoreError::AuthorizationDenied));
    let rejected = manager.lookup_effect(&actor, "refused-overwrite").unwrap().unwrap();
    assert_eq!(rejected.state, LocalFileEffectState::Rejected);
    assert_eq!(fs::read(fixture.files.join("refused.bin")).unwrap(), original);
    drop(sink);
    real.set_member_policy(grant.clone(), "restore-refused-policy");

    let (mut sink, descriptor, guard) = prepare(&manager, &actor, &real, "restored.bin", "restored-overwrite", &replacement);
    auth.mode.store(2, Ordering::SeqCst);
    let start = Instant::now();
    assert_eq!(commit(&mut sink, &descriptor, &guard), Err(CoreError::AuthorizationDenied));
    let restored_us = start.elapsed().as_micros();
    let restored = manager.lookup_effect(&actor, "restored-overwrite").unwrap().unwrap();
    assert_eq!(restored.state, LocalFileEffectState::Restored);
    assert_eq!(restored.failure, Some(LocalFileEffectFailure::Denied));
    assert_eq!(fs::read(fixture.files.join("restored.bin")).unwrap(), original);
    assert_eq!(auth.read_between_writes.load(Ordering::SeqCst), 1);
    let effects: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.overwrite_effects", &[]).unwrap().get(0);
    assert!(commit(&mut sink, &descriptor, &guard).is_err(), "no automatic mutation retry");
    assert_eq!(fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.overwrite_effects", &[]).unwrap().get::<_, i64>(0), effects);
    drop(sink);
    real.set_member_policy(grant.clone(), "restore-restored-policy");
    let (root, _) = root_page(&manager, &actor);
    let later = manager.mutate(&actor, &LocalFileMutationRequest { operation_id: "after-restored".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: root.entry_ref, name: "later.bin".into() } }, 503).unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    assert!(later.accepted_sequence > restored.accepted_sequence);

    let mut refusal = ReceiptRefusal(fixture.connect_file());
    refusal.0.batch_execute("CREATE FUNCTION yichen_local_files.fixture_overwrite_receipt_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.state='applied' AND NEW.operation_id='unknown-overwrite' THEN RAISE EXCEPTION 'owned fixture receipt refusal'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_overwrite_receipt_fail BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_overwrite_receipt_fail();").unwrap();
    let (mut sink, descriptor, guard) = prepare(&manager, &actor, &real, "unknown.bin", "unknown-overwrite", &replacement);
    assert!(commit(&mut sink, &descriptor, &guard).is_err());
    let unknown = manager.lookup_effect(&actor, "unknown-overwrite").unwrap().unwrap();
    assert_eq!(unknown.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(fs::read(fixture.files.join("unknown.bin")).unwrap(), replacement, "native applied before receipt rejection; never auto-restored/replayed");
    drop(sink);
    drop(refusal);
    assert!(matches!(manager.admit_selected_file_source(&owner, &fixture.files.join("unknown.bin"), FileTransferLimits::default(), 504), Err(FileError::Denied)));
    let (_, page) = root_page(&manager, &actor);
    assert!(!page.entries.iter().any(|entry| entry.display_name == "unknown.bin"));
    fs::rename(fixture.files.join("unknown.bin"), fixture.files.join("quarantined-original.bin")).unwrap();
    assert!(matches!(manager.admit_selected_file_source(&owner, &fixture.files.join("quarantined-original.bin"), FileTransferLimits::default(), 505), Err(FileError::Denied)), "same entity cannot evade quarantine by a new path");
    fs::write(fixture.files.join("unknown.bin"), b"distinct recreated entity").unwrap();
    assert!(manager.admit_selected_file_source(&owner, &fixture.files.join("unknown.bin"), FileTransferLimits::default(), 506).is_ok());
    let retained: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.overwrite_effects WHERE NOT backup_retired", &[]).unwrap().get(0);
    assert_eq!(retained, 1, "only unknown backup retains its bounded reservation");
    let lifetime = manager.native_lifecycle();
    lifetime.request_stop();
    assert!(lifetime.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    fs::write(fixture.root.join("overwrite-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "protocol":yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION,"normal_worker":true,"original_bytes":original.len(),"replacement_bytes":replacement.len(),
        "applied_us":applied_us,"restored_us":restored_us,"phase_fences":auth.phase_calls.load(Ordering::SeqCst),"read_between_writes":1,
        "applied":receipt,"rejected":rejected,"restored":restored,"unknown":unknown,"later":later,"retained_backups":retained,
        "actual_worker_exit":lifetime.actual_exit(),"scope":"owned synthetic PG/native domain; not Desktop/signed canonical/UI/SMB or stress"
    })).unwrap()).unwrap();
}
