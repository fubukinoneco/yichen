#![cfg(all(windows, feature = "worker-proof"))]
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

use sha2::{Digest, Sha256};
use std::{fs, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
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
fn remote(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn context(a: &authorization::RealAuthorization) -> AuthenticatedTransferContext {
    AuthenticatedTransferContext { source_id: a.workspace.clone(), actor: TransferActor::ServerMember {
        member_id: a.member.clone(), device_id: a.device.clone() }, session_binding: "4".repeat(32), connection_epoch: 1 }
}
fn bind_source_directory(manager: &LocalFileManager, owner: &TrustedFileActor) -> LocalFileDirectoryBindingReceipt {
    let directory = manager.enter_root(owner, "root", 497).unwrap();
    let receipt = manager.register_directory_binding(owner, &LocalFileDirectoryBindingRequest {
        operation_id: "bind-source".into(), directory_ref: directory.entry_ref,
        expected_revision: directory.revision, display_name: "Selected overwrite source".into() }, 498).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert!(receipt.target.as_ref().unwrap().directory_anchor.starts_with("loc:"));
    receipt
}
fn grant_source(a: &authorization::RealAuthorization, target: &LocalFileDirectoryTarget) {
    let grant = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        ServerFileAuthorizationRule { rule_id: "selected-source".into(), root_id: target.root_id.clone(),
            root_security_generation: target.root_security_generation, definition_version: target.definition_version,
            directory_anchor: target.directory_anchor.clone(), include_descendants: true,
            allow: vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download], deny: vec![] }] };
    a.set_member_policy(grant.clone(), "selected-source-grant"); *a.grant.lock().unwrap() = grant;
}
fn source(manager: &LocalFileManager, actor: &TrustedFileActor, a: &authorization::RealAuthorization, anchor: &str) -> DownloadPreparationSource {
    let root = manager.enter_published_directory(actor, anchor, 500).unwrap();
    let entry = manager.list(actor, &LocalFileListRequest { directory_ref: root.entry_ref, cursor: None, page_size: 64 }, 501)
        .unwrap().entries.into_iter().find(|entry| entry.display_name == "body.bin").unwrap();
    DownloadPreparationSource { source_id: a.workspace.clone(), actor: context(a).actor,
        entry_ref: entry.entry_ref, expected_revision: entry.revision, total_bytes: entry.byte_length.unwrap() }
}
struct SourceGuard {
    file: Mutex<LocalFileTransferSource>, context: AuthenticatedTransferContext, descriptor: UnifiedTransferDescriptor,
}
impl AuthorizationGuard for SourceGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if *context != self.context || *descriptor != self.descriptor { return Err(CoreError::AuthorizationDenied); }
        let current = self.file.lock().unwrap().describe()?;
        if current.object != descriptor.source || current.total_bytes != descriptor.total_bytes { return Err(CoreError::Conflict); }
        Ok(())
    }
}
fn receive(manager: &Arc<LocalFileManager>, actor: &TrustedFileActor, a: &authorization::RealAuthorization,
    source: &DownloadPreparationSource, operation: &str, sink: &mut LocalFileTransferSink, bytes: &[u8])
    -> (UnifiedTransferDescriptor, Arc<SourceGuard>) {
    let file = manager.transfer_source(actor, &source.entry_ref, &source.expected_revision, FileTransferLimits::default(), 502).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: source.source_id.clone(), transfer_id: unique(), idempotency_key: operation.into() }, direction: TransferDirection::Download,
        source: file.describe().unwrap().object, sink: sink.sink_object().clone(), total_bytes: source.total_bytes,
        chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let guard = Arc::new(SourceGuard { file: Mutex::new(file), context: context(a), descriptor: descriptor.clone() });
    sink.bind_download_descriptor(&descriptor, &context(a), guard.clone()).unwrap();
    let staging = sink.staging_id().to_owned();
    for (index, chunk) in bytes.chunks(4).enumerate() {
        sink.write_chunk(&descriptor, &staging, index as u64 * 4, chunk).unwrap();
    }
    (descriptor, guard)
}
fn write_released(path: &Path, bytes: &[u8]) {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::write(path, bytes) {
            Ok(()) => return,
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("original target reader was not released: {error}"),
        }
    }
}
fn read_released(path: &Path) -> Vec<u8> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::read(path) {
            Ok(bytes) => return bytes,
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("original overwrite cap was not released: {error}"),
        }
    }
}
fn snapshot(path: &Path) -> yichen_file_native::ObjectSnapshot {
    let parent = yichen_file_native::NativeDirectory::open_trusted(path.parent().unwrap()).unwrap();
    parent.open_file(path.file_name().unwrap(), false).unwrap().snapshot().unwrap()
}

#[test]
#[ignore = "consolidated same-version worker and isolated owned PostgreSQL gate only"]
fn selected_overwrite_worker_consumes_exact_original_pair_and_unknown_never_replays() {
    let f = fixture::Fixture::for_selected_destination();
    let owner = local_actor(&f.authorization); let member = remote(&f.authorization); let limits = FileTransferLimits::default();
    let exe = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("same-version worker"));
    let manager = Arc::new(LocalFileManager::new_with_worker(f.store(), f.authorization.clone(), f.binding(), FileWorkerConfig::production(exe)).unwrap());
    *f.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    // The trusted fixture host already captured its actual A1 source at startup.
    let captured_source = manager.shared_source_binding().unwrap();
    assert_eq!(captured_source.workspace_id.as_deref(), Some(f.authorization.workspace.as_str())); assert_eq!(captured_source.version, 1);
    let mut connected = f.connected();
    connected.source = yichen_file_native::resolve_logical_drive(yichen_file_native::LogicalDrive::new(b'I').unwrap()).unwrap().source;
    let root = manager.configure_root(&owner, "bind", "root", &connected, false, None, false).unwrap();
    assert_eq!(root.source_kind, RootSourceKind::LegacySubtree); assert!(!root.published);
    // Substitute only this owned fixture source for a discovered mapped drive.
    let mut mapped = root.clone(); mapped.source_kind = RootSourceKind::MappedDrive;
    let mapped_json = serde_json::to_value(&mapped).unwrap();
    assert_eq!(f.connect_file().execute("UPDATE yichen_local_files.roots SET binding_json=$2 WHERE root_id=$1", &[&root.root_id, &mapped_json]).unwrap(), 1);
    let stored_source: RootBinding = serde_json::from_value(f.connect_file().query_one(
        "SELECT binding_json FROM yichen_local_files.roots WHERE root_id=$1", &[&root.root_id]).unwrap().get(0)).unwrap();
    assert_eq!(stored_source, mapped, "registration and the A1 projection consume this same persisted root binding");
    let source_binding = bind_source_directory(&manager, &owner);
    let source_target = source_binding.target.as_ref().unwrap();
    assert_eq!(source_target.root_security_generation, root.security_generation);
    assert_eq!(source_target.definition_version, root.definition_version);
    assert!(matches!(manager.enter_published_directory(&member, &source_target.directory_anchor, 499), Err(FileError::Denied)), "registration is not a grant");
    grant_source(&f.authorization, source_target);
    let selected = f.root.join("selected-existing"); fs::create_dir(&selected).unwrap();
    assert!(selected.starts_with(&f.root));
    let bytes = fs::read(f.files.join("body.bin")).unwrap(); let source = source(&manager, &member, &f.authorization, &source_target.directory_anchor);
    let target = selected.join("existing.bin"); fs::write(&target, b"original target bytes").unwrap();
    fs::write(selected.join("existing.bin:fixture"), b"preserved ADS").unwrap();
    let before = snapshot(&target);
    assert!(matches!(manager.prepare_selected_existing_download_receiver_durable(&member, &target, "denied", &source, limits, 503), Err(FileError::Denied)));
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner, &selected, "existing.bin", "create-refusal", &source, limits, 503), Err(FileError::Conflict)));
    let mut sink = manager.prepare_selected_existing_download_receiver_durable(&owner, &target, "existing-success", &source, limits, 504).unwrap();
    let prepared = manager.lookup_download_preparation(&owner, "existing-success").unwrap();
    assert_eq!(prepared.state, DownloadPreparationState::Prepared);
    assert!(matches!(manager.validate_selected_download_preparation(&owner, "existing-success", &selected, "existing.bin", &source), Err(FileError::Conflict)));
    manager.validate_selected_existing_download_preparation(&owner, "existing-success", &target, &source).unwrap();
    let proof: serde_json::Value = f.connect_file().query_one("SELECT preparation_json FROM yichen_local_files.staging WHERE operation_id='existing-success'", &[]).unwrap().get(0);
    assert_eq!(proof["selected_destination"]["target"]["sha256"], sha(b"original target bytes"));
    assert!(proof.get("root").is_none());
    let (descriptor, guard) = receive(&manager, &member, &f.authorization, &source, "existing-success", &mut sink, &bytes);
    let stage = sink.staging_id().to_owned();
    let receipt = sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &stage, sha256: &sha(&bytes) }, &context(&f.authorization), guard.as_ref()).unwrap();
    assert_eq!(manager.lookup_download_receipt(&owner, &stage, &descriptor, &context(&f.authorization), guard.as_ref()).unwrap(), Some(receipt));
    drop(sink); drop(guard);
    assert_eq!(read_released(&target), bytes);
    let after = snapshot(&target);
    assert_eq!(after.identity, before.identity); assert_eq!(after.creation_time, before.creation_time);
    assert_eq!(fs::read(&target).unwrap(), bytes); assert_eq!(fs::read(selected.join("existing.bin:fixture")).unwrap(), b"preserved ADS");
    assert_eq!(manager.lookup_download_preparation(&owner, "existing-success").unwrap().state, DownloadPreparationState::Bound);
    manager.validate_selected_existing_download_preparation(&owner, "existing-success", &target, &source).unwrap();
    assert!(matches!(manager.prepare_selected_existing_download_receiver_durable(&owner, &target, "existing-success", &source, limits, 504),
        Err(FileError::Conflict)));
    let row = f.connect_file().query_one("SELECT target_anchor,selected_target_json,phase,backup_retired FROM yichen_local_files.overwrite_effects WHERE operation_id='existing-success'", &[]).unwrap();
    assert!(row.get::<_, Option<String>>(0).is_none()); assert_eq!(row.get::<_, serde_json::Value>(1), proof["selected_destination"]);
    assert_eq!(row.get::<_, String>(2), "applied"); assert!(row.get::<_, bool>(3));

    let stale = selected.join("stale.bin"); fs::write(&stale, b"original stale bytes").unwrap();
    let mut sink = manager.prepare_selected_existing_download_receiver_durable(&owner, &stale, "existing-stale", &source, limits, 505).unwrap();
    let (descriptor, guard) = receive(&manager, &member, &f.authorization, &source, "existing-stale", &mut sink, &bytes);
    write_released(&stale, b"third party changed bytes"); let stage = sink.staging_id().to_owned();
    assert_eq!(sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &stage, sha256: &sha(&bytes) }, &context(&f.authorization), guard.as_ref()), Err(CoreError::Conflict));
    assert_eq!(fs::read(&stale).unwrap(), b"third party changed bytes");
    assert_eq!(f.connect_file().query_one("SELECT count(*) FROM yichen_local_files.overwrite_effects WHERE operation_id='existing-stale'", &[]).unwrap().get::<_, i64>(0), 0);
    drop(sink); drop(guard);

    let unknown = selected.join("unknown.bin"); fs::write(&unknown, b"known original unknown target").unwrap();
    let mut sink = manager.prepare_selected_existing_download_receiver_durable(&owner, &unknown, "existing-unknown", &source, limits, 506).unwrap();
    let (descriptor, guard) = receive(&manager, &member, &f.authorization, &source, "existing-unknown", &mut sink, &bytes);
    let stage = sink.staging_id().to_owned();
    f.connect_file().batch_execute("CREATE FUNCTION yichen_local_files.fixture_selected_overwrite_receipt_loss() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='existing-unknown' AND NEW.phase='applied' THEN RAISE EXCEPTION 'original overwrite terminal ACK loss'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_selected_overwrite_receipt_loss BEFORE UPDATE ON yichen_local_files.overwrite_effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_selected_overwrite_receipt_loss();").unwrap();
    assert_eq!(sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &stage, sha256: &sha(&bytes) }, &context(&f.authorization), guard.as_ref()), Err(CoreError::EffectUncertain));
    assert_eq!(manager.lookup_download_receipt(&owner, &stage, &descriptor, &context(&f.authorization), guard.as_ref()), Err(FileError::EffectUncertain));
    f.connect_file().batch_execute("DROP TRIGGER fixture_selected_overwrite_receipt_loss ON yichen_local_files.overwrite_effects; DROP FUNCTION yichen_local_files.fixture_selected_overwrite_receipt_loss();").unwrap();
    assert_eq!(sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &stage, sha256: &sha(&bytes) }, &context(&f.authorization), guard.as_ref()), Err(CoreError::EffectUncertain));
    assert!(matches!(manager.resume_download_receiver(&owner, &stage, &descriptor, &context(&f.authorization), guard.clone()), Err(FileError::EffectUncertain)));
    assert!(matches!(manager.prepare_selected_existing_download_receiver_durable(&owner, &unknown, "existing-unknown", &source, limits, 507), Err(FileError::EffectUncertain)));
    assert_eq!(read_released(&unknown), bytes);
    assert_eq!(manager.lookup_download_preparation(&owner, "existing-unknown").unwrap().state, DownloadPreparationState::Bound);
    manager.validate_selected_existing_download_preparation(&owner, "existing-unknown", &unknown, &source).unwrap();
    assert!(matches!(manager.validate_selected_existing_download_preparation(&owner, "existing-unknown", &target, &source), Err(FileError::Conflict)));
    assert_eq!(f.connect_file().query_one("SELECT count(*) FROM yichen_local_files.overwrite_effects WHERE operation_id='existing-unknown' AND NOT backup_retired", &[]).unwrap().get::<_, i64>(0), 1);
    drop(sink); drop(guard);
    let lifetime = manager.native_lifecycle(); lifetime.request_stop();
    assert!(lifetime.wait_until_terminal(Instant::now() + Duration::from_secs(5))); assert!(lifetime.actual_exit());
    drop(manager);
}
