use super::*;
use std::{ffi::OsStr, panic::{AssertUnwindSafe, catch_unwind, resume_unwind}};
use yichen_file_native::{LogicalDrive, NativeDirectory, NativeError, NativePrivateControlSecurity,
    WindowsIdentityScheme, resolve_logical_drive};

const APPROVED_ROOT: &str = "Z:/database/codex\u{6d4b}\u{8bd5}\u{7528}";
const ACK: &str = "EXACT_Z_OWNER_NETWORK_WRITES_V2";
const ROOT_ID: &str = "smb-write-root";

fn security_witness(parent: &NativeDirectory, name: Option<&OsStr>) -> String {
    parent.diagnostic_security_descriptor(name).unwrap()
}

fn allowed(root: Option<&OsStr>, ack: Option<&OsStr>) -> bool {
    root == Some(OsStr::new(APPROVED_ROOT)) && ack == Some(OsStr::new(ACK))
}

#[test]
fn exact_network_writes_guard_requires_the_original_root_and_explicit_ack_without_io() {
    assert!(allowed(Some(OsStr::new(APPROVED_ROOT)), Some(OsStr::new(ACK))));
    assert!(!allowed(Some(OsStr::new("Z:/database")), Some(OsStr::new(ACK))));
    assert!(!allowed(Some(OsStr::new(APPROVED_ROOT)), None));
    assert!(!allowed(None, Some(OsStr::new(ACK))));
}

fn current_root(manager: &LocalFileManager, owner: &TrustedFileActor) -> LocalFileEntryView {
    manager.enter_root(owner, ROOT_ID, 1000).unwrap()
}

fn child(manager: &LocalFileManager, owner: &TrustedFileActor, parent: &LocalFileEntryView,
    name: &str) -> LocalFileEntryView {
    manager.list(owner, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None,
        page_size: 64 }, 1001).unwrap().entries.into_iter().find(|entry| entry.display_name == name).unwrap()
}

fn effect(manager: &LocalFileManager, owner: &TrustedFileActor, operation: &str,
    mutation: LocalFileMutation) -> LocalFileEffectReceipt {
    let before = manager.native_worker_snapshot();
    let (result, requests) = yichen_file_worker::observe_worker_reads(|| manager.mutate(owner,
        &LocalFileMutationRequest { operation_id: operation.into(), mutation }, 1002));
    if result.is_err() {
        eprintln!("OWNER_SMB_WRITES_MUTATION_FAILURE operation={operation} now=1002 result={result:?} requests={requests:?} before={before:?} after={:?} receipt={:?}",
            manager.native_worker_snapshot(), manager.lookup_effect(owner, operation));
    }
    let receipt = result.unwrap();
    assert_eq!(receipt.state, LocalFileEffectState::Applied);
    assert!(receipt.accepted_sequence.is_some_and(|sequence| sequence > 0));
    receipt
}

fn delete(manager: &LocalFileManager, owner: &TrustedFileActor, operation: &str,
    entry: &LocalFileEntryView) -> LocalFileEffectReceipt {
    effect(manager, owner, operation, LocalFileMutation::Delete { entry_ref: entry.entry_ref.clone(),
        expected_revision: entry.revision.clone() })
}

fn recycled(manager: &LocalFileManager, owner: &TrustedFileActor, operation: &str) -> LocalFileRecycleEntry {
    let entry = manager.list_recycle(owner, None, 64).unwrap().entries.into_iter()
        .find(|entry| entry.operation_id == operation).unwrap();
    assert_eq!(entry.availability, LocalFileRecycleAvailability::Available);
    entry
}

fn canonical_upload(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    context: &AuthenticatedTransferContext, journal: &Arc<PostgresTransferStore>, scheduler: &SharedTransferScheduler,
    selected: &Path, operation: &str, overwrite: Option<&LocalFileEntryView>) -> UnifiedTransferDescriptor {
    let limits = FileTransferLimits::default();
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(operation.as_bytes());
    let source = manager.prepare_selected_file_source(owner, operation, selected, limits, 1001).unwrap();
    let description = source.describe().unwrap();
    source.qualify_native_owner_read(&description.object).unwrap();
    let proof: serde_json::Value = fixture.connect_file().query_one(
        "SELECT proof_json FROM yichen_local_files.native_source_preparations WHERE operation_id=$1", &[&operation]).unwrap().get(0);
    assert_eq!(proof["version"], 2, "network source is a genuine v2 proof, not a readiness flag");
    assert_eq!(proof["location"]["kind"], "native_owner_selection");
    assert_eq!(proof["location"]["continuity"]["version"], 2);
    assert_eq!(proof["location"]["snapshot"]["identity"]["scheme"], "windows_file_index_64");
    let upload = UploadPreparationSource { identity: identity.clone(), actor: context.actor.clone(),
        source: description.object, total_bytes: description.total_bytes, chunk_bytes: 65_536,
        expected_sha256: None, request_sha256: fingerprint.clone() };
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let parent = current_root(manager, owner);
    let target = overwrite.map(|target| (target.entry_ref.as_str(), target.revision.as_str()));
    let mut sink = manager.prepare_upload_receiver(owner, &parent.entry_ref, "uploaded.bin", target,
        operation, &upload, limits, 1002).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Upload,
        source: upload.source, sink: sink.sink_object().clone(), total_bytes: upload.total_bytes,
        chunk_bytes: upload.chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let guard = Arc::new(PersonalPairGuard { context: context.clone(), descriptor: descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) });
    sink.bind_descriptor(&descriptor).unwrap();
    complete_personal_pair(journal.clone(), scheduler.clone(), context, &descriptor, &fingerprint, guard.clone(),
        manager, owner, source, sink, 1010);
    drop(guard);
    let receipt = manager.lookup_transfer_receipt(owner, &descriptor, context).unwrap().unwrap();
    assert_eq!(receipt.identity, descriptor.identity);
    assert_eq!(journal.canonical_task(&identity).unwrap().unwrap().progress.state, UnifiedTransferState::Completed);
    descriptor
}

fn canonical_download(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    context: &AuthenticatedTransferContext, journal: &Arc<PostgresTransferStore>, scheduler: &SharedTransferScheduler,
    destination: &Path, operation: &str, overwrite: bool) {
    let limits = FileTransferLimits::default();
    let entry = child(manager, owner, &current_root(manager, owner), "uploaded.bin");
    let mut source = manager.transfer_source(owner, &entry.entry_ref, &entry.revision, limits, 1101).unwrap();
    let description = source.describe().unwrap();
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(operation.as_bytes());
    let download = DownloadPreparationSource { source_id: context.source_id.clone(), actor: context.actor.clone(),
        entry_ref: entry.entry_ref, expected_revision: entry.revision, total_bytes: description.total_bytes };
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let mut sink = if overwrite {
        manager.prepare_selected_existing_download_receiver_durable(owner, &destination.join("downloaded.bin"),
            operation, &download, limits, 1102).unwrap()
    } else {
        manager.prepare_selected_download_receiver_durable(owner, destination, "downloaded.bin",
            operation, &download, limits, 1102).unwrap()
    };
    let descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Download,
        source: description.object, sink: sink.sink_object().clone(), total_bytes: description.total_bytes,
        chunk_bytes: 65_536, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    source.register_published_source_checkpoint(context, &descriptor, &fingerprint, 1103).unwrap();
    let guard = Arc::new(PersonalPairGuard { context: context.clone(), descriptor: descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) });
    sink.bind_download_descriptor(&descriptor, context, guard.clone()).unwrap();
    complete_personal_pair(journal.clone(), scheduler.clone(), context, &descriptor, &fingerprint, guard.clone(),
        manager, owner, source, sink, 1110);
    drop(guard);
    assert_eq!(journal.canonical_task(&identity).unwrap().unwrap().progress.state, UnifiedTransferState::Completed);
}

struct RejectOriginalReceipt(postgres::Client);
impl RejectOriginalReceipt {
    fn install(fixture: &fixture::Fixture) -> Self {
        let mut client = fixture.connect_file();
        client.batch_execute("CREATE SEQUENCE yichen_local_files.fixture_smb_receipt_fail_count; CREATE FUNCTION yichen_local_files.fixture_smb_receipt_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='smb.file.delete.unknown' AND NEW.state='applied' THEN PERFORM nextval('yichen_local_files.fixture_smb_receipt_fail_count'); RAISE EXCEPTION 'owned original SMB receipt failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_smb_receipt_fail BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_smb_receipt_fail();").unwrap();
        Self(client)
    }
    fn entered(&mut self) -> i64 {
        // nextval survives the intentionally rejected receipt transaction.
        let row = self.0.query_one("SELECT last_value,is_called FROM yichen_local_files.fixture_smb_receipt_fail_count", &[]).unwrap();
        if row.get::<_, bool>(1) { row.get(0) } else { 0 }
    }
}
impl Drop for RejectOriginalReceipt {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS fixture_smb_receipt_fail ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.fixture_smb_receipt_fail(); DROP SEQUENCE IF EXISTS yichen_local_files.fixture_smb_receipt_fail_count;") {
            eprintln!("owned SMB receipt trigger cleanup failed: {error}");
        }
    }
}

#[test]
#[ignore = "fixed authorized Z child, fresh owned PG and one matching normal worker; no mapping or credential changes"]
fn exact_authorized_z_owner_network_writes_selected_v2_and_original_receipts() {
    assert!(allowed(std::env::var_os("YICHEN_SMB_OWNER_NETWORK_ROOT").as_deref(),
        std::env::var_os("YICHEN_SMB_OWNER_NETWORK_ACK").as_deref()), "exact approved root/ack required before IO");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap();
    let program = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_PROGRAM_ROOT").expect("fresh matching normal program"));
    assert!(program.is_absolute() && program.starts_with(workspace.join(".validation/r4-20261012"))
        && program.file_name() == Some(OsStr::new("program")) && !program.components().any(|c| matches!(c, Component::ParentDir)));
    let program = program.canonicalize().unwrap();
    assert!(program.starts_with(workspace.join(".validation/r4-20261012").canonicalize().unwrap())
        && program.file_name() == Some(OsStr::new("program")));
    let config = FileWorkerConfig::production_from_program_root(&program).unwrap();
    let mapped = resolve_logical_drive(LogicalDrive::new(b'Z').unwrap()).expect("existing Windows session mapping");
    assert!(mapped.network);
    let approved = ConnectedRoot { path: PathBuf::from(APPROVED_ROOT), source: mapped.source.clone(),
        label: "Approved owned SMB parent".into(), network: true };
    let _approved_parent = NativeDirectory::open_connected_with_scheme(&approved,
        Some(WindowsIdentityScheme::WindowsFileIndex64)).expect("held approved ancestor metadata only");
    let mut phase = "owned_fixture";
    let mut owned_fixture = None;
    let mut lifecycle = None;
    let mut completed = None;
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let name = format!("r4-network-writes-{}", unique());
        let path = PathBuf::from(APPROVED_ROOT).join(&name);
        fs::create_dir(&path).unwrap();
        println!("OWNER_SMB_WRITES_FIXTURE child={} retained=true", path.display());
        let domain = path.join("domain"); let destination = path.join("selected-destination");
        for directory in [&domain, &destination] { fs::create_dir(directory).unwrap(); }
        let first: Vec<_> = (0..65_541).map(|index| (index % 251) as u8).collect();
        let replacement: Vec<_> = (0..65_549).map(|index| (250 - index % 251) as u8).collect();
        let picked = path.join("picked.bin"); let picked_replacement = path.join("picked-replacement.bin");
        for (file, bytes) in [(&picked, &first), (&picked_replacement, &replacement)] {
            use std::io::Write;
            let mut file = fs::OpenOptions::new().write(true).create_new(true).open(file).unwrap();
            file.write_all(bytes).unwrap(); file.sync_all().unwrap();
        }

        phase = "native_provider_stage_and_publication"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        let native_source = ConnectedRoot { path: path.clone(), source: mapped.source.clone(), label: "Owned primitives".into(), network: true };
        let native = NativeDirectory::open_connected_with_scheme(&native_source, Some(WindowsIdentityScheme::WindowsFileIndex64)).unwrap();
        let parent_security = security_witness(&native, None);
        let private = native.create_private_directory("native-private").expect("qualified control slot with ordinary server ACL inheritance");
        assert_eq!(private.control_security().unwrap(), NativePrivateControlSecurity::QualifiedNetworkShareAcl);
        assert_eq!(security_witness(&native, None), parent_security, "creating a control slot must not edit the existing share parent ACL");
        let mut stage = private.create_staging("native-stage.bin").unwrap();
        stage.write_range(0, b"native-owned-stage").unwrap(); stage.sync().unwrap();
        assert!(matches!(private.open_staging(OsStr::new("native-stage.bin")), Err(NativeError::Conflict)),
            "the original SMB stage handle must exclude a second data writer");
        let before = stage.snapshot().unwrap();
        assert_eq!(before.identity.scheme(), WindowsIdentityScheme::WindowsFileIndex64);
        let publication = stage.publish_new_file(&native, "native-published.bin", before).unwrap();
        assert_eq!(publication.snapshot.identity, before.identity);
        assert_eq!(publication.snapshot.creation_time, before.creation_time);
        assert!(!publication.snapshot.directory);
        assert_eq!(publication.snapshot.length, before.length);
        assert_eq!(publication.snapshot.attributes, before.attributes);
        assert_eq!(stage.read_range(publication.snapshot, 0, 18).unwrap(), b"native-owned-stage");
        assert_ne!(publication.dacl_sha256, [0; 32]); assert_ne!(publication.parent_dacl_sha256, [0; 32]);
        assert!(stage.publish_new_file(&native, "must-not-republish.bin", publication.snapshot).is_err());
        let replacement_stage = private.create_staging("native-stage.bin").unwrap();
        assert_eq!(stage.publish_new_file(&native, "must-not-borrow-slot.bin", publication.snapshot), Err(NativeError::VersionConflict));
        let replacement_snapshot = replacement_stage.snapshot().unwrap(); drop(replacement_stage);
        assert!(matches!(private.open_owned_staging(OsStr::new("native-stage.bin"), before.identity,
            before.creation_time, before.length), Err(NativeError::VersionConflict)));
        drop(stage);
        let plain = native.open_directory(OsStr::new("native-private")).unwrap();
        let mut ordinary = plain.create_file("ordinary-not-stage.bin").unwrap();
        ordinary.write_range(0, b"ordinary owned body").unwrap();
        let ordinary_snapshot = ordinary.snapshot().unwrap();
        assert_eq!(ordinary.publish_new_file(&native, "must-not-publish-ordinary.bin", ordinary_snapshot), Err(NativeError::UnsafeObject));
        assert_eq!(private.qualify_live_owned_staging(OsStr::new("ordinary-not-stage.bin"), &ordinary,
            ordinary_snapshot, ordinary_snapshot.length), Err(NativeError::AccessDenied));
        drop(ordinary);
        phase = "native_original_stage_busy_birth_and_exact_cleanup"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        let mut cleanup = private.create_staging("exact-cleanup.bin").unwrap();
        cleanup.write_range(0, b"owned cleanup body").unwrap(); cleanup.sync().unwrap();
        let cleanup_snapshot = cleanup.snapshot().unwrap();
        assert!(matches!(private.open_owned_staging(OsStr::new("exact-cleanup.bin"), cleanup_snapshot.identity,
            cleanup_snapshot.creation_time, cleanup_snapshot.length), Err(NativeError::Conflict)));
        drop(cleanup);
        assert!(matches!(private.open_owned_staging(OsStr::new("exact-cleanup.bin"), cleanup_snapshot.identity,
            cleanup_snapshot.creation_time + 1, cleanup_snapshot.length), Err(NativeError::VersionConflict)));
        let mut exact = private.open_owned_staging(OsStr::new("exact-cleanup.bin"), cleanup_snapshot.identity,
            cleanup_snapshot.creation_time, cleanup_snapshot.length).unwrap();
        exact.remove_owned().unwrap();
        assert!(!path.join("native-private/exact-cleanup.bin").exists());
        assert_eq!(plain.metadata(OsStr::new("native-stage.bin")).unwrap(), replacement_snapshot);
        assert_eq!(fs::read(path.join("native-private/ordinary-not-stage.bin")).unwrap(), b"ordinary owned body");
        assert!(!path.join("must-not-republish.bin").exists() && !path.join("must-not-borrow-slot.bin").exists()
            && !path.join("must-not-publish-ordinary.bin").exists());
        assert_eq!(security_witness(&native, None), parent_security);
        drop(exact); drop(plain); drop(private); drop(native);

        phase = "owned_pg_and_normal_worker"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        owned_fixture = Some(fixture::Fixture::for_source_preparation());
        let fixture = owned_fixture.as_ref().unwrap(); let real = fixture.authorization.clone();
        let owner = local_actor(&real); let remote = member(&real, &"4".repeat(32), 1);
        let manager = Arc::new(LocalFileManager::new_with_worker_observed(fixture.store(),
            Arc::new(CurrentAuthorization(real.clone())), fixture.binding(), config, |created| {
                lifecycle = Some(created); Ok(())
            }).unwrap());
        *real.manager.lock().unwrap() = Arc::downgrade(&manager);
        let connected = ConnectedRoot { path: domain.clone(), source: mapped.source.clone(), label: "Owned SMB writes".into(), network: true };
        let binding = manager.configure_root(&owner, "smb.configure", ROOT_ID, &connected, false, None, false).unwrap();
        assert_eq!(binding.source_kind, RootSourceKind::LegacySubtree); assert!(!binding.published);
        assert_eq!(binding.identity.scheme(), WindowsIdentityScheme::WindowsFileIndex64);
        assert_eq!(binding.continuity.as_ref().unwrap().version, 2);
        let configured = manager.configure_private_control(&owner, "smb.private", ROOT_ID).unwrap();
        let control_name = String::from_utf16(&configured.private_control.as_ref().unwrap().name_utf16).unwrap();
        let browse_root = current_root(&manager, &owner);
        let listing = manager.list(&owner, &LocalFileListRequest { directory_ref: browse_root.entry_ref,
            cursor: None, page_size: 64 }, 1000).unwrap();
        assert!(listing.entries.iter().all(|entry| entry.display_name != control_name),
            "application control slots are excluded from the ordinary file projection");
        assert!(matches!(manager.enter_root(&remote, ROOT_ID, 1000), Err(FileError::Denied)));
        let context = AuthenticatedTransferContext { source_id: "personal-fixture".into(),
            actor: TransferActor::LocalCaller { caller_id: real.owner_person.clone(), device_id: real.device.clone() },
            session_binding: "smb-personal-original-epoch".into(), connection_epoch: 1 };
        let journal = Arc::new(PostgresTransferStore::new(fixture.connect_file()));
        let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();

        phase = "canonical_upload_selected_v2_and_resume"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        canonical_upload(fixture, &manager, &owner, &context, &journal, &scheduler, &picked, "smb.upload", None);
        assert_eq!(fs::read(domain.join("uploaded.bin")).unwrap(), first);
        phase = "canonical_selected_network_download_and_resume"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        canonical_download(fixture, &manager, &owner, &context, &journal, &scheduler, &destination, "smb.download", false);
        assert_eq!(fs::read(destination.join("downloaded.bin")).unwrap(), first);
        let domain_native = NativeDirectory::open_connected_with_scheme(&connected, Some(WindowsIdentityScheme::WindowsFileIndex64)).unwrap();
        let original = domain_native.metadata(OsStr::new("uploaded.bin")).unwrap();
        let selected_connected = ConnectedRoot { path: destination.clone(), source: mapped.source.clone(), label: String::new(), network: true };
        let selected_native = NativeDirectory::open_connected_with_scheme(&selected_connected, Some(WindowsIdentityScheme::WindowsFileIndex64)).unwrap();
        let selected_original = selected_native.metadata(OsStr::new("downloaded.bin")).unwrap();
        let original_security = security_witness(&domain_native, Some(OsStr::new("uploaded.bin")));
        let selected_original_security = security_witness(&selected_native, Some(OsStr::new("downloaded.bin")));
        drop(domain_native); drop(selected_native);
        phase = "canonical_bound_and_selected_overwrite"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        let target = child(&manager, &owner, &current_root(&manager, &owner), "uploaded.bin");
        canonical_upload(fixture, &manager, &owner, &context, &journal, &scheduler, &picked_replacement,
            "smb.upload.overwrite", Some(&target));
        canonical_download(fixture, &manager, &owner, &context, &journal, &scheduler, &destination, "smb.download.overwrite", true);
        assert_eq!(fs::read(domain.join("uploaded.bin")).unwrap(), replacement);
        assert_eq!(fs::read(destination.join("downloaded.bin")).unwrap(), replacement);
        let native = NativeDirectory::open_connected_with_scheme(&connected, Some(WindowsIdentityScheme::WindowsFileIndex64)).unwrap();
        assert_eq!(native.metadata(OsStr::new("uploaded.bin")).unwrap().identity, original.identity);
        let selected_native = NativeDirectory::open_connected_with_scheme(&selected_connected, Some(WindowsIdentityScheme::WindowsFileIndex64)).unwrap();
        assert_eq!(selected_native.metadata(OsStr::new("downloaded.bin")).unwrap().identity, selected_original.identity);
        assert_eq!(security_witness(&native, Some(OsStr::new("uploaded.bin"))), original_security);
        assert_eq!(security_witness(&selected_native, Some(OsStr::new("downloaded.bin"))), selected_original_security);
        drop(native); drop(selected_native);

        phase = "mkdir_file_directory_same_root_move_and_collision_fifo"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        let root = current_root(&manager, &owner);
        let folder = effect(&manager, &owner, "smb.mkdir", LocalFileMutation::Mkdir { parent_ref: root.entry_ref.clone(), name: "destination".into() }).entry.unwrap();
        effect(&manager, &owner, "smb.create", LocalFileMutation::CreateFile { parent_ref: root.entry_ref.clone(), name: "empty.bin".into() });
        let empty = child(&manager, &owner, &root, "empty.bin");
        let renamed = effect(&manager, &owner, "smb.rename", LocalFileMutation::MoveRename { source_ref: empty.entry_ref,
            expected_revision: empty.revision, parent_ref: root.entry_ref.clone(), name: "renamed.bin".into() }).entry.unwrap();
        effect(&manager, &owner, "smb.move.file", LocalFileMutation::MoveRename { source_ref: renamed.entry_ref,
            expected_revision: renamed.revision, parent_ref: folder.entry_ref.clone(), name: "moved.bin".into() });
        let tree = effect(&manager, &owner, "smb.mkdir.tree", LocalFileMutation::Mkdir { parent_ref: root.entry_ref.clone(), name: "tree".into() }).entry.unwrap();
        effect(&manager, &owner, "smb.tree.child", LocalFileMutation::CreateFile { parent_ref: tree.entry_ref.clone(), name: "leaf.bin".into() });
        let tree = child(&manager, &owner, &root, "tree");
        effect(&manager, &owner, "smb.move.directory", LocalFileMutation::MoveRename { source_ref: tree.entry_ref,
            expected_revision: tree.revision, parent_ref: folder.entry_ref.clone(), name: "moved-tree".into() });
        assert!(domain.join("destination/moved-tree/leaf.bin").is_file());
        let collided = LocalFileMutationRequest { operation_id: "smb.create.collision".into(),
            mutation: LocalFileMutation::CreateFile { parent_ref: root.entry_ref.clone(), name: "uploaded.bin".into() } };
        assert_eq!(manager.mutate(&owner, &collided, 1200), Err(FileError::Conflict));
        let rejected = manager.lookup_effect(&owner, &collided.operation_id).unwrap().unwrap();
        assert_eq!(rejected.state, LocalFileEffectState::Rejected);
        let later = effect(&manager, &owner, "smb.after.collision", LocalFileMutation::CreateFile { parent_ref: root.entry_ref.clone(), name: "after-collision.bin".into() });
        assert!(later.accepted_sequence > rejected.accepted_sequence);
        assert_eq!(fs::read(domain.join("uploaded.bin")).unwrap(), replacement);

        phase = "file_directory_recycle_restore_and_owner_only_purge"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        let file = child(&manager, &owner, &folder, "moved.bin");
        let domain_native = NativeDirectory::open_connected_with_scheme(&connected, Some(WindowsIdentityScheme::WindowsFileIndex64)).unwrap();
        let folder_native = domain_native.open_directory(OsStr::new("destination")).unwrap();
        let file_security = security_witness(&folder_native, Some(OsStr::new("moved.bin")));
        delete(&manager, &owner, "smb.delete.file", &file);
        let current = recycled(&manager, &owner, "smb.delete.file");
        let restore = LocalFileRecycleRestoreOriginalRequest { operation_id: "smb.restore.file".into(),
            recycle_id: current.recycle_id.clone(), expected_revision: current.revision.clone() };
        let (denied, requests) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle_original(&remote, &restore, 1300));
        assert_eq!(denied, Err(FileError::Denied)); assert_eq!(requests.ipc_requests, 0);
        let restored = manager.restore_recycle_original(&owner, &restore, 1301).unwrap();
        assert_eq!(restored.state, LocalFileEffectState::Applied);
        let (replay, requests) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle_original(&owner, &restore, 1302));
        assert_eq!(replay.unwrap(), restored); assert_eq!(requests.ipc_requests, 0);
        assert_eq!(security_witness(&folder_native, Some(OsStr::new("moved.bin"))), file_security);
        let file = child(&manager, &owner, &folder, "moved.bin");
        delete(&manager, &owner, "smb.delete.file.collision", &file);
        let current = recycled(&manager, &owner, "smb.delete.file.collision");
        fs::write(domain.join("destination/moved.bin"), b"owned-occupied-target").unwrap();
        assert_eq!(manager.restore_recycle_original(&owner, &LocalFileRecycleRestoreOriginalRequest {
            operation_id: "smb.restore.file.collision".into(), recycle_id: current.recycle_id.clone(),
            expected_revision: current.revision.clone() }, 1303), Err(FileError::Conflict));
        assert_eq!(fs::read(domain.join("destination/moved.bin")).unwrap(), b"owned-occupied-target");
        let selected_restore = manager.restore_recycle(&owner, &LocalFileRecycleRestoreRequest {
            operation_id: "smb.restore.file.selected".into(), recycle_id: current.recycle_id,
            expected_revision: current.revision, parent_ref: folder.entry_ref.clone(), name: "restored.bin".into() }, 1304).unwrap();
        assert_eq!(selected_restore.state, LocalFileEffectState::Applied);
        let tree = child(&manager, &owner, &folder, "moved-tree");
        delete(&manager, &owner, "smb.delete.tree", &tree);
        let current = recycled(&manager, &owner, "smb.delete.tree");
        let restored = manager.restore_recycle_original(&owner, &LocalFileRecycleRestoreOriginalRequest {
            operation_id: "smb.restore.tree".into(), recycle_id: current.recycle_id, expected_revision: current.revision }, 1303).unwrap();
        assert_eq!(restored.state, LocalFileEffectState::Applied);
        assert!(domain.join("destination/moved-tree/leaf.bin").is_file());
        for (name, operation) in [("restored.bin", "smb.delete.file.purge"), ("moved-tree", "smb.delete.tree.purge")] {
            let entry = child(&manager, &owner, &folder, name);
            delete(&manager, &owner, operation, &entry);
            let current = recycled(&manager, &owner, operation);
            let request = LocalFileRecyclePurgeRequest { operation_id: format!("{operation}.finish"),
                recycle_id: current.recycle_id, expected_revision: current.revision };
            let (denied, requests) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&remote, &request,
                &mut |_| LocalFileRecyclePurgeControl::Continue, 1304));
            assert_eq!(denied, Err(FileError::Denied)); assert_eq!(requests.ipc_requests, 0);
            let purged = manager.purge_recycle(&owner, &request, &mut |_| LocalFileRecyclePurgeControl::Continue, 1305).unwrap();
            assert!(matches!(purged.outcome, Some(LocalFileRecyclePurgeOutcome::Completed { .. })));
            assert_eq!(purged.progress.removed, if entry.kind == LocalFileEntryKind::Directory { 2 } else { 1 });
            let manifest: serde_json::Value = fixture.connect_file().query_one(
                "SELECT manifest_json FROM yichen_local_files.directory_effects WHERE operation_id=$1", &[&request.operation_id]).unwrap().get(0);
            assert_eq!(manifest["version"], 2, "ID64 purge never relabels its immutable manifest as legacy ID128");
            let (replay, requests) = yichen_file_worker::observe_worker_reads(|| manager.purge_recycle(&owner, &request,
                &mut |_| LocalFileRecyclePurgeControl::Continue, 1306));
            assert_eq!(replay.unwrap(), purged); assert_eq!(requests.ipc_requests, 0);
        }

        phase = "original_unknown_receipt_no_replay_and_later_fifo"; println!("OWNER_SMB_WRITES_PHASE phase={phase}");
        let original = child(&manager, &owner, &root, "uploaded.bin");
        let request = LocalFileMutationRequest { operation_id: "smb.file.delete.unknown".into(),
            mutation: LocalFileMutation::Delete { entry_ref: original.entry_ref, expected_revision: original.revision } };
        let mut refusal = RejectOriginalReceipt::install(fixture);
        let before = manager.native_worker_snapshot();
        let (result, requests) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&owner, &request, 1400));
        let after = manager.native_worker_snapshot();
        let trigger_entries = refusal.entered();
        println!("OWNER_SMB_WRITES_UNKNOWN_INJECTION operation={} now=1400 result={result:?} trigger_entries={trigger_entries} requests={requests:?} before={before:?} after={after:?}", request.operation_id);
        assert_eq!(result, Err(FileError::EffectUncertain));
        assert_eq!(trigger_entries, 1, "Unknown must be the original SQL receipt refusal, not an earlier native failure");
        drop(refusal);
        let unknown = manager.lookup_effect(&owner, &request.operation_id).unwrap().unwrap();
        assert_eq!(unknown.state, LocalFileEffectState::ReconcileRequired);
        let (retry, requests) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&owner, &request, 1401));
        assert_eq!(retry, Err(FileError::EffectUncertain)); assert_eq!(requests.ipc_requests, 0);
        let later = effect(&manager, &owner, "smb.after.unknown", LocalFileMutation::CreateFile {
            parent_ref: root.entry_ref.clone(), name: "after-unknown.bin".into() });
        assert!(later.accepted_sequence > unknown.accepted_sequence);
        real.source_live.store(false, Ordering::Release);
        let (denied, requests) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&owner,
            &LocalFileMutationRequest { operation_id: "smb.revoked".into(), mutation: LocalFileMutation::CreateFile {
                parent_ref: root.entry_ref, name: "must-not-create.bin".into() } }, 1402));
        assert_eq!(denied, Err(FileError::Denied)); assert_eq!(requests.ipc_requests, 0);
        real.source_live.store(true, Ordering::Release);
        assert!(!domain.join("must-not-create.bin").exists());
        assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
        stop(&manager); drop(manager);
        completed = Some(name);
    }));
    let worker_cleanup = catch_unwind(AssertUnwindSafe(|| {
        let Some(life) = &lifecycle else { return true; };
        life.request_stop();
        let terminal = life.wait_until_terminal(Instant::now() + Duration::from_secs(10)) && life.actual_exit();
        println!("OWNER_SMB_WRITES_CLEANUP phase={phase} terminal={terminal} snapshot={:?}", life.snapshot());
        terminal
    }));
    let pg_cleanup = catch_unwind(AssertUnwindSafe(|| drop(owned_fixture.take())));
    if let Err(failure) = outcome {
        eprintln!("OWNER_SMB_WRITES_FAILURE phase={phase} worker_cleanup_ok={} pg_fixture_drop_ok={}",
            matches!(&worker_cleanup, Ok(true)), pg_cleanup.is_ok());
        resume_unwind(failure);
    }
    assert!(worker_cleanup.unwrap(), "actual owned worker exit required");
    if let Err(failure) = pg_cleanup { resume_unwind(failure); }
    println!("YICHEN_EXACT_SMB_OWNER_NETWORK_WRITES_V2 fixture={} native_control_security=qualified_network_share_acl os_private_claim=false native_stage_publication=true original_slot_busy_birth_exact_cleanup_neighbors=true owner_legacy_child=true selected_v2=true canonical_upload_download_reopen=true bound_selected_overwrite_same_entity_acl=true mkdir_same_root_file_directory_move=true recycle_restore_original_acl_purge_owner_only=true collision_unknown_original_receipts_later_fifo=true source_admission_refusal=true actual_worker_exit=true pg_fixture_drop_completed=true mapping_credentials_unchanged=true shared_a1_gui_physical_disconnect_qualified=false", completed.unwrap());
}
