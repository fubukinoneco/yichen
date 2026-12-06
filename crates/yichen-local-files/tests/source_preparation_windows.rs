#![cfg(all(windows, feature = "worker-proof", feature = "read-diagnostics"))]
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
#[path = "support/source_preparation_cancellation.rs"]
mod cancellation;
#[path = "support/network_writes_windows.rs"]
mod network_writes;

use sha2::{Digest, Sha256};
use std::{
    fs,
    os::windows::ffi::OsStringExt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::ServerAuthorizationActor;
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError, CoreLimits, TransferSource};
use yichen_transfer::{CanonicalTransferWorkerLease, PersistedTransferSession, PostgresTransferStore,
    SharedTransferScheduler, TaskVisibility};

fn unique() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner {
        owner_id: a.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(),
        device_id: a.device.clone(),
    }
}
fn member(a: &authorization::RealAuthorization, session: &str, epoch: u64) -> TrustedFileActor {
    TrustedFileActor::ServerMember {
        workspace_id: a.workspace.clone(),
        session_id: session.into(),
        member_id: a.member.clone(),
        device_id: a.device.clone(),
        connection_epoch: epoch,
    }
}
fn context(
    a: &authorization::RealAuthorization,
    session: &str,
    epoch: u64,
) -> AuthenticatedTransferContext {
    AuthenticatedTransferContext {
        source_id: a.workspace.clone(),
        actor: TransferActor::ServerMember {
            member_id: a.member.clone(),
            device_id: a.device.clone(),
        },
        session_binding: session.into(),
        connection_epoch: epoch,
    }
}

// This fixture adds the current native device qualification to the reusable
// real-A1 adapter. It delegates all server/member decisions to the actual store.
struct CurrentAuthorization(Arc<authorization::RealAuthorization>);
impl CurrentAuthorization {
    fn qualify(&self, actor: &TrustedFileActor) -> Result<(), FileError> {
        if matches!(actor, TrustedFileActor::LocalOwner { device_id, .. } if device_id != &self.0.device)
        {
            return Err(FileError::Denied);
        }
        Ok(())
    }
}
impl LocalFileAuthorizationPort for CurrentAuthorization {
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        self.qualify(actor)?;
        self.0.authorize(actor, target, action)
    }
    fn action_snapshot(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.qualify(actor)?;
        self.0.action_snapshot(actor)
    }
    fn fenced_effect(
        &self,
        actor: &TrustedFileActor,
        checks: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify(actor)?;
        self.0.fenced_effect(actor, checks, effect)
    }
    fn fenced_root_change(
        &self,
        actor: &TrustedFileActor,
        published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        self.qualify(actor)?;
        self.0.fenced_root_change(actor, published, effect)
    }
}

fn new_manager(fixture: &fixture::Fixture) -> Arc<LocalFileManager> {
    let executable = PathBuf::from(
        std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal same-version worker"),
    );
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(
        LocalFileManager::new_with_worker(
            fixture.store(),
            Arc::new(CurrentAuthorization(fixture.authorization.clone())),
            fixture.binding(),
            FileWorkerConfig::production(executable),
        )
        .unwrap(),
    );
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    manager
}
fn wait_writer_release(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => {
                drop(file);
                return;
            }
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(error) => panic!("owned source actual writer release: {error}"),
        }
    }
}
fn stop(manager: &Arc<LocalFileManager>) -> LocalFileNativeLifecycle {
    let life = manager.native_lifecycle();
    life.request_stop();
    assert!(life.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(life.actual_exit());
    life
}
fn descriptor(
    source: &LocalFileTransferSource,
    real: &authorization::RealAuthorization,
    operation: &str,
) -> UnifiedTransferDescriptor {
    let source = source.describe().unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: real.workspace.clone(),
            transfer_id: format!("canonical-{operation}"),
            idempotency_key: operation.into(),
        },
        direction: TransferDirection::Download,
        source: source.object,
        sink: TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: "a".repeat(64),
            version: "b".repeat(64),
            binding_generation: 1,
        },
        total_bytes: source.total_bytes,
        chunk_bytes: 16,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: None,
    };
    descriptor.validate().unwrap();
    descriptor
}
fn remote_source(
    manager: &Arc<LocalFileManager>,
    real: &authorization::RealAuthorization,
    actor: &TrustedFileActor,
    now: u64,
) -> (LocalFileTransferSource, LocalFileEntryView) {
    let root = manager.enter_root(actor, "root", now).unwrap();
    let page = manager
        .list(
            actor,
            &LocalFileListRequest {
                directory_ref: root.entry_ref,
                cursor: None,
                page_size: 64,
            },
            now + 1,
        )
        .unwrap();
    let entry = page
        .entries
        .into_iter()
        .find(|entry| entry.display_name == "body.bin")
        .unwrap();
    assert_eq!(
        real.workspace,
        manager
            .shared_source_binding()
            .unwrap()
            .workspace_id
            .unwrap()
    );
    let source = manager
        .transfer_source(
            actor,
            &entry.entry_ref,
            &entry.revision,
            FileTransferLimits::default(),
            now + 2,
        )
        .unwrap();
    (source, entry)
}

struct PersonalPairGuard {
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
    journal: Arc<PostgresTransferStore>,
    lease: Mutex<CanonicalTransferWorkerLease>,
}
impl AuthorizationGuard for PersonalPairGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        if context != &self.context || descriptor != &self.descriptor { return Err(CoreError::AuthorizationDenied); }
        self.lease.lock().unwrap().check_original_identity(&descriptor.identity)?;
        if let Some(task) = self.journal.canonical_task(&descriptor.identity)? {
            if task.actor != context.actor || task.descriptor != *descriptor || task.visibility != TaskVisibility::Private {
                return Err(CoreError::AuthorizationDenied);
            }
        } else if !matches!(point, AuthorizationPoint::Enqueue | AuthorizationPoint::Resume) {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

fn complete_personal_pair(journal: Arc<PostgresTransferStore>, scheduler: SharedTransferScheduler,
    context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor, fingerprint: &str,
    guard: Arc<PersonalPairGuard>, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    mut source: LocalFileTransferSource, mut sink: LocalFileTransferSink,
    now: u64) -> String {
    let staging = sink.staging_id().to_owned();
    let mut session = PersistedTransferSession::enqueue(journal.clone(), scheduler.clone(), descriptor.clone(), context.clone(),
        fingerprint, None, staging.clone(), now + 60_000, now, CoreLimits::default(), guard.as_ref(),
        TaskVisibility::Private, Some("personal-pair.bin")).unwrap();
    session.admit(now + 1, guard.as_ref()).unwrap();
    sink.qualify_current_write(descriptor, sink.staging_id(), context).unwrap();
    assert!(session.transfer_next(now + 2, Instant::now() + Duration::from_secs(5), &AtomicBool::new(false),
        guard.as_ref(), &mut source, &mut sink).unwrap());
    let accepted_sequence = session.task().accepted_sequence;
    let verified_bytes = session.task().progress.verified_bytes;
    assert_eq!(verified_bytes, u64::from(descriptor.chunk_bytes));
    drop(session);
    drop(source);
    drop(sink);
    // Reopen only original durable proofs and stage after releasing all body
    // handles. The canonical restore must retain its first verified range.
    let limits = FileTransferLimits::default();
    let mut source = match descriptor.direction {
        TransferDirection::Upload => manager.reopen_selected_file_source(owner,
            &descriptor.identity.idempotency_key, limits, now + 3).unwrap(),
        TransferDirection::Download => {
            let checkpoint = manager.lookup_published_source_checkpoint(owner, context, descriptor, fingerprint).unwrap();
            manager.reopen_published_file_source(owner, context, &checkpoint, limits, now + 3).unwrap()
        }
        _ => unreachable!(),
    };
    source.qualify_native_owner_read(&descriptor.source).unwrap();
    let mut sink = match descriptor.direction {
        TransferDirection::Upload => manager.resume_transfer_sink(owner, &staging, descriptor).unwrap(),
        TransferDirection::Download => manager.resume_download_receiver(owner, &staging, descriptor, context, guard.clone()).unwrap(),
        _ => unreachable!(),
    };
    let mut session = PersistedTransferSession::restore(journal.clone(), scheduler, &descriptor.identity,
        context.clone(), now + 3, CoreLimits::default(), guard.as_ref(), &source, &mut sink).unwrap();
    assert_eq!(session.task().accepted_sequence, accepted_sequence);
    assert_eq!(session.task().progress.verified_bytes, verified_bytes);
    assert_eq!(session.task().staging_id, staging);
    while session.transfer_next(now + 4, Instant::now() + Duration::from_secs(5), &AtomicBool::new(false),
        guard.as_ref(), &mut source, &mut sink).unwrap() {}
    let digest = session.verify_received(now + 5, guard.as_ref(), &source, &mut sink).unwrap();
    let receipt = session.commit(now + 6, guard.as_ref(), &source, &mut sink).unwrap();
    assert_eq!(receipt.actor, context.actor);
    assert_eq!(receipt.identity, descriptor.identity);
    assert_eq!(receipt.sha256, digest);
    assert_eq!(session.task().visibility, TaskVisibility::Private);
    assert_eq!(session.task().progress.state, UnifiedTransferState::Completed);
    assert_eq!(journal.canonical_task(&descriptor.identity).unwrap().unwrap().receipt, Some(receipt));
    digest
}

#[test]
#[ignore = "normal same-version worker and isolated owned PG; real source/receiver/canonical/FIFO personal pair"]
fn personal_upload_download_pair_original_source_receiver_and_fifo_without_namespace_aliases() {
    let fixture = fixture::Fixture::for_source_preparation();
    let manager = new_manager(&fixture);
    let owner = local_actor(&fixture.authorization);
    let context = AuthenticatedTransferContext { source_id: "personal-fixture".into(),
        actor: TransferActor::LocalCaller { caller_id: fixture.authorization.owner_person.clone(),
            device_id: fixture.authorization.device.clone() }, session_binding: "personal-pair-epoch".into(), connection_epoch: 1 };
    let limits = FileTransferLimits::default();
    manager.configure_root(&owner, "personal-pair.configure", "root", &fixture.connected(), false, None, false).unwrap();
    manager.configure_private_control(&owner, "personal-pair.private", "root").unwrap();
    let parent = manager.enter_root(&owner, "root", 1000).unwrap();
    let journal = Arc::new(PostgresTransferStore::new(fixture.connect_file()));
    let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
    let bytes: Vec<_> = (0..131_077).map(|index| (index % 251) as u8).collect();
    let selected = fixture.root.join("personal-picked.bin");
    fs::write(&selected, &bytes).unwrap();
    let operation = "personal-pair.upload";
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(b"original personal upload request");
    let source = manager.prepare_selected_file_source(&owner, operation, &selected, limits, 1001).unwrap();
    let snapshot = source.describe().unwrap();
    source.qualify_native_owner_read(&snapshot.object).unwrap();
    let upload = UploadPreparationSource { identity: identity.clone(), actor: context.actor.clone(), source: snapshot.object,
        total_bytes: snapshot.total_bytes, chunk_bytes: 65_536, expected_sha256: None, request_sha256: fingerprint.clone() };
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let mut wrong_upload = upload.clone(); wrong_upload.source.version = "different-version".into();
    assert!(matches!(manager.prepare_upload_receiver(&owner, &parent.entry_ref, "personal-uploaded.bin", None,
        operation, &wrong_upload, limits, 1002), Err(FileError::Conflict)));
    wrong_upload = upload.clone();
    wrong_upload.identity.idempotency_key = "personal-pair.other-operation".into();
    assert!(manager.prepare_upload_receiver(&owner, &parent.entry_ref, "personal-uploaded.bin", None,
        operation, &wrong_upload, limits, 1002).is_err());
    let empty: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.staging WHERE operation_id=$1",
        &[&operation]).unwrap().get(0);
    assert_eq!(empty, 0, "mismatched immutable source cannot allocate a same-op stage");
    let mut sink = manager.prepare_upload_receiver(&owner, &parent.entry_ref, "personal-uploaded.bin", None,
        operation, &upload, limits, 1003).unwrap();
    assert!(matches!(manager.mutate(&owner, &LocalFileMutationRequest { operation_id: operation.into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: parent.entry_ref.clone(), name: "must-not-alias.bin".into() } },
        1003), Err(FileError::Conflict)));
    assert!(!fixture.files.join("must-not-alias.bin").exists());
    let upload_descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Upload,
        source: upload.source.clone(), sink: sink.sink_object().clone(), total_bytes: upload.total_bytes,
        chunk_bytes: upload.chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let guard = Arc::new(PersonalPairGuard { context: context.clone(), descriptor: upload_descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) });
    sink.bind_descriptor(&upload_descriptor).unwrap();
    assert!(journal.canonical_task(&identity).unwrap().is_none(), "a source and receiver preparation are not acceptance");
    let upload_sha = complete_personal_pair(journal.clone(), scheduler.clone(), &context, &upload_descriptor,
        &fingerprint, guard.clone(), &manager, &owner, source, sink, 1010);
    drop(guard);
    assert_eq!(fs::read(fixture.files.join("personal-uploaded.bin")).unwrap(), bytes);
    assert_eq!(manager.lookup_transfer_receipt(&owner, &upload_descriptor, &context).unwrap().unwrap().sha256, upload_sha);

    let entries = manager.list(&owner, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None,
        page_size: 64 }, 1100).unwrap().entries;
    let entry = entries.into_iter().find(|entry| entry.display_name == "personal-uploaded.bin").unwrap();
    let mut source = manager.transfer_source(&owner, &entry.entry_ref, &entry.revision, limits, 1101).unwrap();
    let snapshot = source.describe().unwrap();
    source.qualify_native_owner_read(&snapshot.object).unwrap();
    let operation = "personal-pair.download";
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(b"original personal download request");
    let destination = fixture.root.join("personal-download-target");
    fs::create_dir(&destination).unwrap();
    let download = DownloadPreparationSource { source_id: context.source_id.clone(), actor: context.actor.clone(),
        entry_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), total_bytes: snapshot.total_bytes };
    let mut wrong_download = download.clone();
    wrong_download.actor = TransferActor::LocalCaller { caller_id: fixture.authorization.owner_person.clone(), device_id: "2".repeat(32) };
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner, &destination, "wrong-device.bin",
        "personal-pair.wrong-device", &wrong_download, limits, 1102), Err(FileError::Denied)));
    wrong_download = download.clone();
    wrong_download.source_id = "another-personal-workspace".into();
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner, &destination, "wrong-source.bin",
        "personal-pair.wrong-source", &wrong_download, limits, 1102), Err(FileError::Denied)));
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let mut sink = manager.prepare_selected_download_receiver_durable(&owner, &destination, "personal-downloaded.bin",
        operation, &download, limits, 1102).unwrap();
    let download_descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Download,
        source: snapshot.object, sink: sink.sink_object().clone(), total_bytes: snapshot.total_bytes,
        chunk_bytes: 65_536, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let mut wrong_descriptor = download_descriptor.clone(); wrong_descriptor.sink.object_id = "a".repeat(64);
    assert!(source.register_published_source_checkpoint(&context, &wrong_descriptor, &fingerprint, 1103).is_err());
    let empty: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.native_source_preparations WHERE operation_id=$1",
        &[&operation]).unwrap().get(0);
    assert_eq!(empty, 0, "different stage cannot borrow the original receiver operation");
    let checkpoint = source.register_published_source_checkpoint(&context, &download_descriptor, &fingerprint, 1103).unwrap();
    assert_eq!(checkpoint.descriptor(), &download_descriptor);
    assert!(source.register_published_source_checkpoint(&context, &wrong_descriptor, &fingerprint, 1104).is_err());
    let guard = Arc::new(PersonalPairGuard { context: context.clone(), descriptor: download_descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) });
    sink.bind_download_descriptor(&download_descriptor, &context, guard.clone()).unwrap();
    assert!(sink.qualify_current_write(&download_descriptor, sink.staging_id(), &context).is_err(),
        "a Bound receiver still cannot authorize WriteStaging before canonical acceptance");
    assert!(journal.canonical_task(&identity).unwrap().is_none());
    let staging = sink.staging_id().to_owned();
    let download_sha = complete_personal_pair(journal.clone(), scheduler.clone(), &context, &download_descriptor,
        &fingerprint, guard.clone(), &manager, &owner, source, sink, 1110);
    assert_eq!(fs::read(destination.join("personal-downloaded.bin")).unwrap(), bytes);
    assert_eq!(manager.lookup_download_receipt(&owner, &staging, &download_descriptor, &context,
        guard.as_ref()).unwrap().unwrap().sha256, download_sha);
    drop(guard);
    let count: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effect_queue WHERE operation_id IN ($1,$2)",
        &[&"personal-pair.upload", &"personal-pair.download"]).unwrap().get(0);
    assert_eq!(count, 2, "both commits use only their original FIFO effect");
    assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
    stop(&manager);
    drop(manager);
    drop(fixture);
}

#[test]
#[ignore = "normal proto4 worker, isolated PG/A1, exact owned file source proof and original-op reopen"]
fn original_selection_and_published_source_reopen_without_path_replay_or_ram_refs() {
    let fixture = fixture::Fixture::for_source_preparation();
    let real = fixture.authorization.clone();
    let owner = local_actor(&real);
    let remote = member(&real, &"4".repeat(32), 1);
    let ctx = context(&real, &"4".repeat(32), 1);
    let selected = fixture.files.join("deep").join("native-source.bin");
    let other = fixture.files.join("other-source.bin");
    let bytes: Vec<_> = (0..128).map(|i| (i % 251) as u8).collect();
    fs::write(&selected, &bytes).unwrap();
    fs::write(&other, b"different owned selection").unwrap();
    fs::write(fixture.files.join("body.bin"), &bytes).unwrap();
    let limits = FileTransferLimits::default();
    let manager = new_manager(&fixture);
    let started = Instant::now();

    assert!(manager.known_root_views(&owner).unwrap().is_empty());
    let mut source = manager
        .prepare_selected_file_source(&owner, "native-selection", &selected, limits, 500)
        .unwrap();
    let object = source.describe().unwrap().object;
    assert_eq!(source.selected_source_operation(), Some("native-selection"));
    assert_eq!(
        object.binding_generation, 1,
        "native selection admission is not a RootBinding generation"
    );
    assert!(
        manager.known_root_views(&owner).unwrap().is_empty(),
        "selection must not enroll or publish a root"
    );
    assert!(
        manager
            .root_authorization_projection(&owner)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        manager.prepare_selected_file_source(&remote, "member-selection", &selected, limits, 500),
        Err(FileError::Denied)
    ));
    let wrong_owner = TrustedFileActor::LocalOwner {
        owner_id: real.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(),
        device_id: "9".repeat(32),
    };
    assert!(matches!(
        manager.reopen_selected_file_source(&wrong_owner, "native-selection", limits, 501),
        Err(FileError::Denied)
    ));
    assert!(matches!(
        manager.prepare_selected_file_source(&owner, "native-selection", &other, limits, 501),
        Err(FileError::Conflict)
    ));
    let duplicate = manager
        .prepare_selected_file_source(&owner, "native-selection", &selected, limits, 501)
        .unwrap();
    assert_eq!(duplicate.describe().unwrap().object, object);
    drop(duplicate);
    let metadata = manager
        .lookup_selected_file_source_preparation(&owner, "native-selection")
        .unwrap();
    assert_eq!(metadata.object, object);
    assert_eq!(metadata.total_bytes, bytes.len() as u64);
    assert!(source.authorize_view_for(&remote).is_err());
    assert!(source.reauthenticate_source(&remote).is_err());
    let selected_descriptor = descriptor(&source, &real, "native-selection");
    assert!(
        source
            .with_download_acceptance(&ctx, &selected_descriptor, None, || Ok(()))
            .is_err()
    );

    let depth = selected
        .components()
        .filter(|part| matches!(part, Component::Normal(_)))
        .count() as u64;
    let (raw, commands) = yichen_file_worker::observe_worker_reads(|| {
        (0..4)
            .map(|n| source.read_chunk(&object, n * 16, 16).unwrap())
            .flatten()
            .collect::<Vec<_>>()
    });
    assert_eq!(raw, bytes[..64]);
    assert_eq!(commands.commands.root_opens, 0);
    assert_eq!(commands.commands.directory_opens, 0);
    assert_eq!(commands.commands.file_opens, 0);
    assert_eq!(commands.commands.drive_resolutions, 0);
    assert_eq!(commands.commands.continuity_queries, 0);
    assert_eq!(commands.commands.list_requests, 0);
    assert_eq!(commands.commands.range_reads, 4);
    assert_eq!(commands.commands.directory_snapshots, 8 * depth);
    assert_eq!(commands.commands.file_snapshots, 8);
    assert_eq!(commands.ipc_requests, 8 * depth + 12);
    let warm_samples_us: Vec<_> = (0..20)
        .map(|_| {
            let start = Instant::now();
            assert_eq!(source.read_chunk(&object, 0, 16).unwrap(), bytes[..16]);
            start.elapsed().as_micros() as u64
        })
        .collect();
    real.source_live.store(false, Ordering::Release);
    assert!(
        source.read_chunk(&object, 0, 16).is_err(),
        "current source loss is not bypassed by held ancestors"
    );
    real.source_live.store(true, Ordering::Release);
    assert_eq!(source.read_chunk(&object, 0, 16).unwrap(), bytes[..16]);
    assert_eq!(
        fs::OpenOptions::new()
            .write(true)
            .open(&selected)
            .unwrap_err()
            .raw_os_error(),
        Some(32)
    );
    drop(source); // Every synchronous raw read has returned before this Drop.
    wait_writer_release(&selected);
    let reopened = manager
        .reopen_selected_file_source(&owner, "native-selection", limits, 600)
        .unwrap();
    assert_eq!(reopened.describe().unwrap().object, object);
    drop(reopened);
    wait_writer_release(&selected);
    fs::write(&selected, b"changed original version").unwrap();
    assert!(
        manager
            .reopen_selected_file_source(&owner, "native-selection", limits, 601)
            .is_err()
    );
    // Error paths also release opaque caps asynchronously. Observe the actual
    // writer release before renaming this synthetic entity.
    wait_writer_release(&selected);
    let retired = fixture
        .files
        .join("deep")
        .join("native-source-original.bin");
    fs::rename(&selected, &retired).unwrap();
    fs::write(&selected, &bytes).unwrap();
    assert!(
        manager
            .reopen_selected_file_source(&owner, "native-selection", limits, 602)
            .is_err(),
        "same route/body is not the original entity/birth"
    );

    manager
        .configure_root(
            &owner,
            "configure",
            "root",
            &fixture.connected(),
            false,
            None,
            false,
        )
        .unwrap();
    let private = manager
        .configure_private_control(&owner, "private", "root")
        .unwrap();
    let root = manager
        .configure_root(
            &owner,
            "publish",
            "root",
            &fixture.connected(),
            true,
            Some(private.security_generation),
            false,
        )
        .unwrap();
    real.permit_root(&root);
    let private_path = fixture.files.join(std::ffi::OsString::from_wide(
        &root.private_control.as_ref().unwrap().name_utf16,
    ));
    fs::write(private_path.join("private.bin"), b"owned internal cache").unwrap();
    assert!(matches!(
        manager.prepare_selected_file_source(
            &owner,
            "private-selection",
            &private_path.join("private.bin"),
            limits,
            603
        ),
        Err(FileError::Denied)
    ));
    let root_view = manager.enter_root(&owner, "root", 604).unwrap();
    assert!(matches!(
        manager.mutate(
            &owner,
            &LocalFileMutationRequest {
                operation_id: "native-selection".into(),
                mutation: LocalFileMutation::CreateFile {
                    parent_ref: root_view.entry_ref.clone(),
                    name: "must-not-create.bin".into()
                }
            },
            605
        ),
        Err(FileError::Conflict)
    ));
    assert!(!fixture.files.join("must-not-create.bin").exists());
    let prep_source = DownloadPreparationSource {
        source_id: real.workspace.clone(),
        actor: ctx.actor.clone(),
        entry_ref: "a".repeat(64),
        expected_revision: "b".repeat(64),
        total_bytes: bytes.len() as u64,
    };
    assert!(matches!(
        manager.prepare_selected_download_receiver_durable(
            &owner,
            &fixture.files,
            "not-a-new-stage.bin",
            "native-selection",
            &prep_source,
            limits,
            605
        ),
        Err(FileError::Conflict)
    ));
    let staging_count: i64 = fixture
        .connect_file()
        .query_one("SELECT count(*) FROM yichen_local_files.staging", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        staging_count, 0,
        "source operation cannot allocate receiver staging"
    );
    let later = manager
        .mutate(
            &owner,
            &LocalFileMutationRequest {
                operation_id: "after-source-reservation".into(),
                mutation: LocalFileMutation::CreateFile {
                    parent_ref: root_view.entry_ref,
                    name: "later.bin".into(),
                },
            },
            606,
        )
        .unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    assert!(matches!(
        manager.prepare_selected_file_source(
            &owner,
            "after-source-reservation",
            &other,
            limits,
            607
        ),
        Err(FileError::Conflict)
    ));

    let (published_source, old_entry) = remote_source(&manager, &real, &remote, 700);
    let original_descriptor = descriptor(&published_source, &real, "published-original");
    let fingerprint = sha(b"complete immutable enqueue fixture request");
    let checkpoint = published_source
        .register_published_source_checkpoint(&ctx, &original_descriptor, &fingerprint, 703)
        .unwrap();
    assert_eq!(checkpoint.descriptor(), &original_descriptor);
    assert!(
        manager
            .lookup_effect(&remote, "published-original")
            .unwrap()
            .is_none(),
        "file source proof is not canonical admission or a FIFO effect"
    );
    assert!(matches!(
        published_source.register_published_source_checkpoint(
            &ctx,
            &original_descriptor,
            &sha(b"changed original request"),
            704
        ),
        Err(FileError::Conflict)
    ));
    assert!(
        manager
            .lookup_selected_file_source_preparation(&owner, "published-original")
            .is_err()
    );
    let saved = manager
        .lookup_published_source_checkpoint(&remote, &ctx, &original_descriptor, &fingerprint)
        .unwrap();
    assert_eq!(saved.descriptor(), checkpoint.descriptor());
    let mut bad_context = ctx.clone();
    bad_context.connection_epoch = 2;
    assert!(matches!(
        manager.lookup_published_source_checkpoint(
            &remote,
            &bad_context,
            &original_descriptor,
            &fingerprint
        ),
        Err(FileError::Denied)
    ));
    let policy = real.grant.lock().unwrap().clone();
    real.set_member_policy(
        ServerAuthorizationSnapshot::default(),
        "revoke-original-source",
    );
    assert!(
        manager
            .lookup_published_source_checkpoint(&remote, &ctx, &original_descriptor, &fingerprint)
            .is_err()
    );
    real.set_member_policy(policy.clone(), "restore-original-source");
    drop(saved);
    drop(published_source);
    wait_writer_release(&fixture.files.join("body.bin"));

    let first_life = stop(&manager);
    drop(manager);
    let manager = new_manager(&fixture);
    let fresh_session = "7".repeat(32);
    fixture.connect_a1().execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) SELECT $1,workspace_id,server_id,member_id,person_id,device_id,policy_generation,'active',created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms FROM yichen_server.short_sessions WHERE session_id=$2",
        &[&fresh_session, &ctx.session_binding]).unwrap();
    fixture
        .connect_a1()
        .execute(
            "UPDATE yichen_server.short_sessions SET state='expired' WHERE session_id=$1",
            &[&ctx.session_binding],
        )
        .unwrap();
    let fresh_actor = member(&real, &fresh_session, 2);
    let fresh_context = context(&real, &fresh_session, 2);
    assert!(
        manager
            .lookup_published_source_checkpoint(&remote, &ctx, &original_descriptor, &fingerprint)
            .is_err(),
        "old actual session is not reusable"
    );
    let absent_reference = manager
        .transfer_source(
            &fresh_actor,
            &old_entry.entry_ref,
            &old_entry.revision,
            limits,
            600_000,
        )
        .err();
    assert_eq!(
        absent_reference,
        Some(FileError::Denied),
        "new manager's empty registry rejects an absent RAM capability; only a retained expired lease is StaleReference"
    );
    let persisted = manager
        .lookup_published_source_checkpoint(
            &fresh_actor,
            &fresh_context,
            &original_descriptor,
            &fingerprint,
        )
        .unwrap();
    let mut resumed = manager
        .reopen_published_file_source(&fresh_actor, &fresh_context, &persisted, limits, 600_000)
        .unwrap();
    assert_eq!(
        resumed.describe().unwrap().object,
        original_descriptor.source
    );
    assert_eq!(
        resumed
            .read_chunk(&original_descriptor.source, 0, 16)
            .unwrap(),
        bytes[..16]
    );
    drop(resumed);
    wait_writer_release(&fixture.files.join("body.bin"));
    fs::write(fixture.files.join("body.bin"), b"changed published source").unwrap();
    assert!(
        manager
            .reopen_published_file_source(&fresh_actor, &fresh_context, &persisted, limits, 600_001)
            .is_err()
    );
    wait_writer_release(&fixture.files.join("body.bin"));
    let moved = fixture.files.join("body-original.bin");
    fs::rename(fixture.files.join("body.bin"), &moved).unwrap();
    fs::write(fixture.files.join("body.bin"), &bytes).unwrap();
    assert!(
        manager
            .reopen_published_file_source(&fresh_actor, &fresh_context, &persisted, limits, 600_002)
            .is_err()
    );
    let rebound = manager
        .configure_root(
            &owner,
            "rebind-original-source",
            "root",
            &fixture.connected(),
            true,
            Some(root.security_generation),
            true,
        )
        .unwrap();
    assert!(matches!(
        manager.lookup_published_source_checkpoint(
            &fresh_actor,
            &fresh_context,
            &original_descriptor,
            &fingerprint
        ),
        Err(FileError::StaleReference)
    ));
    let mut new_policy = policy;
    for rule in &mut new_policy.file_rules {
        rule.root_security_generation = rebound.security_generation;
        rule.definition_version = rebound.definition_version;
    }
    real.set_member_policy(new_policy, "grant-current-source-generation");
    let (current_source, _) = remote_source(&manager, &real, &fresh_actor, 600_010);
    let current_descriptor = descriptor(&current_source, &real, "published-current");
    let current_sha = sha(b"new legitimate original task");
    current_source
        .register_published_source_checkpoint(
            &fresh_context,
            &current_descriptor,
            &current_sha,
            600_013,
        )
        .unwrap();
    drop(current_source);
    let authorization_actor = ServerAuthorizationActor::LocalOwner(real.owner.clone());
    let current_member = real
        .store
        .load_member_authorization(&authorization_actor, &real.member, 100)
        .unwrap();
    real.store
        .revoke_member_device(
            &authorization_actor,
            &real.member,
            &real.device,
            current_member.revision,
            "revoke-source-device",
            "worker.proof",
            100,
        )
        .unwrap();
    assert!(
        manager
            .lookup_published_source_checkpoint(
                &fresh_actor,
                &fresh_context,
                &current_descriptor,
                &current_sha
            )
            .is_err()
    );
    let final_life = stop(&manager);
    let proof_count: i64 = fixture
        .connect_file()
        .query_one(
            "SELECT count(*) FROM yichen_local_files.native_source_preparations",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(proof_count, 3);
    fs::write(fixture.root.join("source-preparation-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "protocol": yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION, "normal_worker": true,
        "elapsed_us": started.elapsed().as_micros(), "proof_count": proof_count, "staging_count": staging_count,
        "native_original_object": object, "native_location_generation": 1, "raw_bytes": raw.len(),
        "held_directory_caps": depth, "multi_chunk_commands": commands.commands, "multi_chunk_ipc": commands.ipc_requests,
        "command_measurement_scope": "completed host commands; normal child OS counters are disabled and not inferred",
        "warm_sample_definition": "20 successive 16-byte reads, same held native selection and current owner checks, no path resolve/list/hash",
        "warm_samples_us": warm_samples_us, "native_drop_writer_release": true,
        "old_manager_actual_exit": first_life.actual_exit(), "new_manager_original_descriptor": original_descriptor,
        "fresh_session_original_object_reopened": true, "no_ram_ref_required": true,
        "changed_version_entity_root_device_and_a1_refused": true, "original_operation_conflicts": true,
        "later_effect": later, "final_actual_exit": final_life.actual_exit(),
        "scope": "owned PG/actual A1/production native worker and private source proofs; no canonical acceptance, picker UI, signed Host, SMB, other OS or 12h retirement"
    })).unwrap()).unwrap();
}

#[test]
#[ignore = "fixed approved Z child, fresh owned PG, existing normal worker; owner-only domain read"]
fn exact_authorized_z_owner_legacy_domain_list_preview_download_and_boundaries() {
    use std::{ffi::OsStr, io::Write, panic::{AssertUnwindSafe, catch_unwind, resume_unwind}};
    use yichen_file_native::{LogicalDrive, NativeDirectory, WindowsIdentityScheme, resolve_logical_drive};
    use yichen_transfer::core::CoreError;

    const ROOT: &str = "Z:/database/codex\u{6d4b}\u{8bd5}\u{7528}";
    const ACK: &str = "EXACT_Z_OWNER_DOMAIN_READ_V1";
    const BODY: &[u8] = b"owned-owner-domain-smb-read\n";
    assert_eq!(std::env::var_os("YICHEN_SMB_OWNER_DOMAIN_ROOT").as_deref(), Some(OsStr::new(ROOT)),
        "fixed approved root required before any IO");
    assert_eq!(std::env::var_os("YICHEN_SMB_OWNER_DOMAIN_ACK").as_deref(), Some(OsStr::new(ACK)),
        "explicit owner-domain acknowledgement required before any IO");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("existing normal read worker"));
    assert_eq!(executable, workspace.join(
        ".validation/r4-20261012/network-file-read-a01/program/runtime/file-worker/yichen-file-worker.exe"),
        "reuse only the current qualified normal worker; no worker preparation");

    println!("OWNER_SMB_DOMAIN_PHASE phase=approved_parent_preflight");
    let mapped = resolve_logical_drive(LogicalDrive::new(b'Z').unwrap()).expect("existing normal Windows Z mapping");
    assert!(mapped.network);
    let approved = ConnectedRoot { path: PathBuf::from(ROOT), source: mapped.source.clone(),
        label: "Owned SMB parent".into(), network: true };
    let _approved_parent = NativeDirectory::open_connected_with_scheme(&approved,
        Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("approved held parent/ancestor metadata only");

    let mut phase = "fresh_owned_pg";
    let mut owned_fixture = None;
    let mut lifecycle = None;
    let mut completed = None;
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        owned_fixture = Some(fixture::Fixture::for_source_preparation());
        let fixture = owned_fixture.as_ref().unwrap();
        let real = fixture.authorization.clone();
        let owner = local_actor(&real);
        phase = "normal_worker_start";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        let manager = Arc::new(LocalFileManager::new_with_worker_observed(fixture.store(),
            Arc::new(CurrentAuthorization(real.clone())), fixture.binding(),
            FileWorkerConfig::production(executable), |created| {
                lifecycle = Some(created);
                Ok(())
            }).expect("normal worker/domain lifecycle registered before child creation"));
        *real.manager.lock().unwrap() = Arc::downgrade(&manager);

        phase = "exclusive_smb_fixture";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        let child = format!("r4-owner-domain-{}", unique());
        let path = PathBuf::from(ROOT).join(&child);
        fs::create_dir(&path).expect("exclusive retained approved child");
        println!("OWNER_SMB_DOMAIN_FIXTURE child={} retained=true", path.display());
        for (name, bytes) in [("body.bin", BODY), ("stale.bin", b"old-version".as_slice())] {
            let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path.join(name))
                .expect("exclusive owned synthetic file");
            file.write_all(bytes).expect("owned fixture bytes");
            file.sync_all().expect("owned fixture sync");
        }
        let connected = ConnectedRoot { path: path.clone(), source: mapped.source.clone(),
            label: "Owner-only SMB domain".into(), network: true };
        phase = "legal_legacy_root";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        let binding = manager.configure_root(&owner, "smb-owner-configure", "smb-owner-root",
            &connected, false, None, false).expect("public unpublished owner LegacySubtree registration");
        assert_eq!(binding.source_kind, RootSourceKind::LegacySubtree);
        assert!(!binding.published && binding.private_control.is_none());
        assert!(binding.network);
        assert!(matches!(binding.identity, StoredIdentity::WindowsFileIndex64 { .. }),
            "the public entry selects its real scheme; no fixture rewrite may manufacture ID64");
        assert_eq!(binding.continuity.as_ref().map(|proof| proof.version), Some(2));

        phase = "domain_list_issued_refs";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        let root = manager.enter_root(&owner, "smb-owner-root", 500).expect("owner enters only registered child");
        let page = manager.list(&owner, &LocalFileListRequest { directory_ref: root.entry_ref,
            cursor: None, page_size: 64 }, 501).expect("domain List of current child only");
        assert_eq!(page.entries.len(), 2);
        assert!(page.next_cursor.is_none());
        let body = page.entries.iter().find(|entry| entry.display_name == "body.bin").unwrap();
        let stale = page.entries.iter().find(|entry| entry.display_name == "stale.bin").unwrap();
        assert_eq!(body.kind, LocalFileEntryKind::File);
        assert_eq!(body.byte_length, Some(BODY.len() as u64));
        for action in [ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download] {
            assert!(body.allowed_actions.contains(&action));
        }
        assert!(!body.mutation_actions.as_ref().unwrap().contains(&ServerFileAction::Delete),
            "this owner read fixture has no private-control recovery slot");

        phase = "owner_preview_and_ordinary_download";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        assert_eq!(manager.read_preview(&owner, &body.entry_ref, &body.revision, 4, 502).unwrap(), &BODY[..4]);
        let mut source = manager.transfer_source(&owner, &body.entry_ref, &body.revision,
            FileTransferLimits::default(), 503).expect("ordinary bound Download source");
        assert_eq!(source.selected_source_operation(), None);
        let description = source.describe().unwrap();
        assert_eq!(description.total_bytes, BODY.len() as u64);
        let object = description.object;
        let mut bytes = source.read_chunk(&object, 0, 4).expect("ordinary first Download bytes");
        bytes.extend(source.read_chunk(&object, 4, BODY.len() as u32 - 4).unwrap());
        assert_eq!(bytes, BODY);
        let mut wrong_object = object.clone();
        wrong_object.version = "0".repeat(64);
        assert_eq!(source.read_chunk(&wrong_object, 0, 4), Err(CoreError::Conflict));

        phase = "owner_and_source_authorization_boundary";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        let wrong_owner = TrustedFileActor::LocalOwner { owner_id: "0".repeat(64),
            personal_workspace_id: "personal-fixture".into(), device_id: real.device.clone() };
        let wrong_device = TrustedFileActor::LocalOwner { owner_id: real.owner_person.clone(),
            personal_workspace_id: "personal-fixture".into(), device_id: "0".repeat(32) };
        for actor in [&wrong_owner, &wrong_device] {
            assert_eq!(manager.read_preview(actor, &body.entry_ref, &body.revision, 4, 504), Err(FileError::Denied));
            assert!(matches!(manager.transfer_source(actor, &body.entry_ref, &body.revision,
                FileTransferLimits::default(), 504), Err(FileError::Denied)));
        }
        let remote = member(&real, &"4".repeat(32), 1);
        assert!(matches!(manager.enter_root(&remote, "smb-owner-root", 504), Err(FileError::Denied)));
        assert_eq!(manager.read_preview(&remote, &body.entry_ref, &body.revision, 4, 504), Err(FileError::Denied));
        assert!(matches!(manager.transfer_source(&remote, &body.entry_ref, &body.revision,
            FileTransferLimits::default(), 504), Err(FileError::Denied)));
        real.source_live.store(false, Ordering::Release);
        assert_eq!(source.read_chunk(&object, 0, 4), Err(CoreError::AuthorizationDenied),
            "held file is not permission to bypass current fixture source admission");
        assert_eq!(manager.read_preview(&owner, &body.entry_ref, &body.revision, 4, 505), Err(FileError::Denied));
        real.source_live.store(true, Ordering::Release);
        assert_eq!(source.read_chunk(&object, 0, 4).unwrap(), &BODY[..4]);

        phase = "unopened_stale_file_version_boundary";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        // This file has only an enum observation, never a held child capability.
        // Changing it does not fight the live body.bin handle's Windows fences.
        fs::write(path.join("stale.bin"), b"changed-length-version").expect("owned unentered version change");
        assert_eq!(manager.read_preview(&owner, &stale.entry_ref, &stale.revision, 4, 506), Err(FileError::Conflict));
        assert!(matches!(manager.transfer_source(&owner, &stale.entry_ref, &stale.revision,
            FileTransferLimits::default(), 506), Err(FileError::Conflict)));
        drop(source);
        phase = "normal_worker_terminal";
        println!("OWNER_SMB_DOMAIN_PHASE phase={phase}");
        stop(&manager);
        drop(manager);
        completed = Some((child, BODY.len()));
    }));

    // Both owned cleanup paths run even when one fails. Never replace the
    // business failure with a later cleanup panic or a fabricated PASS receipt.
    let worker_cleanup = catch_unwind(AssertUnwindSafe(|| {
        let Some(life) = &lifecycle else { return true; };
        let terminal = if outcome.is_err() {
            life.request_stop();
            life.wait_until_terminal(Instant::now() + Duration::from_secs(10))
        } else {
            life.actual_exit()
        };
        println!("OWNER_SMB_DOMAIN_CLEANUP phase={phase} terminal={terminal} actual_worker_exit={} snapshot={:?}",
            life.actual_exit(), life.snapshot());
        terminal
    }));
    let worker_cleanup_ok = matches!(worker_cleanup, Ok(true));
    let fixture_constructed = owned_fixture.is_some();
    let pg_cleanup = catch_unwind(AssertUnwindSafe(|| drop(owned_fixture.take())));
    let pg_cleanup_ok = pg_cleanup.is_ok();
    println!("OWNER_SMB_DOMAIN_CLEANUP phase={phase} fixture_constructed={fixture_constructed} fixture_drop_completed={pg_cleanup_ok}");
    if let Err(failure) = outcome {
        eprintln!("OWNER_SMB_DOMAIN_FAILURE phase={phase} worker_cleanup_confirmed={worker_cleanup_ok} fixture_drop_completed={pg_cleanup_ok}; original panic retained");
        resume_unwind(failure);
    }
    if let Err(failure) = worker_cleanup { resume_unwind(failure); }
    if let Err(failure) = pg_cleanup { resume_unwind(failure); }
    assert!(worker_cleanup_ok, "owned worker terminal must be confirmed");
    let (child, bytes) = completed.expect("only a completed business chain can issue a receipt");
    println!("YICHEN_EXACT_SMB_OWNER_DOMAIN_READ_V1 fixture={child} entries=2 preview_bytes=4 download_bytes={bytes} legacy_unpublished=true owner_ref_issued=true version_conflict_refused=true wrong_owner_device_refused=true member_legacy_refused=true current_source_admission_refused=true actual_worker_exit=true pg_fixture_dropped=true selected_v2=false shared_a1_gui_canonical_qualified=false");
}
