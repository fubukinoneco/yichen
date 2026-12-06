#![cfg(all(windows, feature = "worker-proof", feature = "read-diagnostics"))]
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
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    DISCONNECTION_RETENTION_MS, TransferSink, TransferSource};

fn unique() -> String { let mut b = [0;16]; getrandom::fill(&mut b).unwrap(); b.iter().map(|v|format!("{v:02x}")).collect() }
fn sha(b: &[u8]) -> String { format!("{:x}", Sha256::digest(b)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn context(a: &authorization::RealAuthorization) -> AuthenticatedTransferContext {
    AuthenticatedTransferContext { source_id: a.workspace.clone(), actor: TransferActor::ServerMember {
        member_id: a.member.clone(), device_id: a.device.clone() }, session_binding: "4".repeat(32), connection_epoch: 1 }
}
fn bind_source_directory(manager: &LocalFileManager, owner: &TrustedFileActor, operation: &str, now: u64)
    -> LocalFileDirectoryBindingReceipt {
    let directory = manager.enter_root(owner, "root", now).unwrap();
    let receipt = manager.register_directory_binding(owner, &LocalFileDirectoryBindingRequest {
        operation_id: operation.into(), directory_ref: directory.entry_ref,
        expected_revision: directory.revision, display_name: "Selected download source".into() }, now + 1).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert!(receipt.target.as_ref().unwrap().directory_anchor.starts_with("loc:"));
    receipt
}
fn grant_source(a: &authorization::RealAuthorization, target: &LocalFileDirectoryTarget, operation: &str) {
    let grant = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        ServerFileAuthorizationRule { rule_id: "selected-source".into(), root_id: target.root_id.clone(),
            root_security_generation: target.root_security_generation, definition_version: target.definition_version,
            directory_anchor: target.directory_anchor.clone(), include_descendants: true,
            allow: vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download], deny: vec![] }] };
    a.set_member_policy(grant.clone(), operation); *a.grant.lock().unwrap() = grant;
}
fn entry(manager: &LocalFileManager, a: &TrustedFileActor, anchor: &str, name: &str) -> LocalFileEntryView {
    let root = manager.enter_published_directory(a, anchor, 500).unwrap();
    manager.list(a, &LocalFileListRequest { directory_ref: root.entry_ref, cursor: None, page_size: 64 }, 501)
        .unwrap().entries.into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn selection(a: &authorization::RealAuthorization, entry: &LocalFileEntryView) -> DownloadPreparationSource {
    DownloadPreparationSource { source_id: a.workspace.clone(), actor: context(a).actor,
        entry_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), total_bytes: entry.byte_length.unwrap() }
}
fn stage_binding(f: &fixture::Fixture, op: &str) -> serde_json::Value {
    f.connect_file().query_one("SELECT staging_json FROM yichen_local_files.staging WHERE operation_id=$1", &[&op]).unwrap().get(0)
}
fn stage_path(f: &fixture::Fixture, op: &str) -> PathBuf {
    let value = stage_binding(f, op);
    if value.get("selected_destination").is_some() {
        let slot = &value["selected_destination"]["slot"];
        let reserved: serde_json::Value = f.connect_file().query_one(
            "SELECT binding_json FROM yichen_local_files.private_control_reservations WHERE actor_binding=$1 AND operation_id=$2",
            &[&slot["actor_binding"].as_str().unwrap(), &slot["operation_id"].as_str().unwrap()]).unwrap().get(0);
        let parent: Vec<u16> = if reserved.get("selected_parent").is_some() {
            serde_json::from_value(reserved["selected_parent"]["path_utf16"].clone()).unwrap()
        } else { serde_json::from_value(value["selected_destination"]["parent"]["path_utf16"].clone()).unwrap() };
        let slot_parent = if reserved.get("selected_parent").is_some() {
            PathBuf::from(std::ffi::OsString::from_wide(&parent))
        } else { f.files.clone() };
        let name: Vec<u16> = serde_json::from_value(reserved["name_utf16"].clone()).unwrap();
        let path = slot_parent.join(std::ffi::OsString::from_wide(&name)).join(value["stage_name"].as_str().unwrap());
        assert!(path.starts_with(&f.root)); path
    } else { panic!("selected test stage has no selected destination") }
}
fn wait_release(path: &Path) {
    let deadline = Instant::now()+Duration::from_secs(3);
    loop { match fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => { drop(file); return; }
        Err(e) if e.raw_os_error()==Some(32) && Instant::now()<deadline => std::thread::sleep(Duration::from_millis(10)),
        Err(e) => panic!("exact owned stage release: {e}"),
    }}
}
fn wait_move(from: &Path, to: &Path) {
    let deadline=Instant::now()+Duration::from_secs(3);
    loop { match fs::rename(from,to) {
        Ok(())=>return,
        Err(error) if error.raw_os_error()==Some(32) && Instant::now()<deadline=>std::thread::sleep(Duration::from_millis(10)),
        Err(error)=>panic!("owned directory caps were not actually released: {error}"),
    }}
}
fn count(f: &fixture::Fixture, table: &str) -> i64 {
    assert!(matches!(table, "roots"|"staging"|"private_control_reservations"|"effects"|"entity_anchors"));
    f.connect_file().query_one(&format!("SELECT count(*) FROM yichen_local_files.{table}"), &[]).unwrap().get(0)
}
struct SourceGuard { held: Mutex<LocalFileTransferSource>, context: AuthenticatedTransferContext, descriptor: UnifiedTransferDescriptor }
impl AuthorizationGuard for SourceGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor, _: AuthorizationPoint) -> Result<(), CoreError> {
        if *context != self.context || *descriptor != self.descriptor { return Err(CoreError::AuthorizationDenied); }
        let actual = self.held.lock().unwrap().describe()?;
        if actual.object != descriptor.source || actual.total_bytes != descriptor.total_bytes { return Err(CoreError::Conflict); }
        Ok(())
    }
}
fn bind(f: &fixture::Fixture, manager: &Arc<LocalFileManager>, remote: &TrustedFileActor,
    selected: &DownloadPreparationSource, op: &str, sink: &mut LocalFileTransferSink)
    -> (UnifiedTransferDescriptor, Arc<SourceGuard>) {
    let held = manager.transfer_source(remote, &selected.entry_ref, &selected.expected_revision, FileTransferLimits::default(), 503).unwrap();
    let source = held.describe().unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: f.authorization.workspace.clone(), transfer_id: unique(), idempotency_key: op.into() },
        direction: TransferDirection::Download, source: source.object, sink: sink.sink_object().clone(), total_bytes: source.total_bytes,
        chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    descriptor.validate().unwrap();
    let guard = Arc::new(SourceGuard { held: Mutex::new(held), context: context(&f.authorization), descriptor: descriptor.clone() });
    let stage=sink.staging_id().to_owned();
    assert!(sink.write_chunk(&descriptor,&stage,0,&[]).is_err(),"no bytes before full descriptor bind");
    sink.bind_download_descriptor(&descriptor, &context(&f.authorization), guard.clone()).unwrap();
    (descriptor, guard)
}
struct NativeReceiveIntent { source: DownloadPreparationSource, operation: String, stage: String }
impl UnfinishedReceiverRetirementAuthority for NativeReceiveIntent {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        callback: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        if expected.download_source.as_ref()!=Some(&self.source) || expected.original_operation_id!=self.operation || expected.staging_id!=self.stage {
            return Err(FileError::Denied);
        }
        callback(&ReceiverRetirementEvidence::NativeDownload { source: self.source.clone(), connection: NativeReceiverConnectionState::Disconnected })
    }
}
struct RejectMetadata(postgres::Client);
impl RejectMetadata {
    fn new(f: &fixture::Fixture, op: &str, slot: bool) -> Self {
        assert!(op.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'));
        let mut client=f.connect_file();
        let (table, condition) = if slot { ("private_control_reservations", format!(
            "NEW.state='created' AND EXISTS(SELECT 1 FROM yichen_local_files.effects e WHERE e.actor_binding=NEW.actor_binding AND e.operation_id=NEW.operation_id AND e.intent_json->>'original_preparation'='{op}')"))
        } else { ("staging",format!("NEW.operation_id='{op}' AND NEW.preparation_state='prepared'")) };
        client.batch_execute(&format!("CREATE FUNCTION yichen_local_files.fixture_selected_reject() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF {condition} THEN RAISE EXCEPTION 'actual owned create before metadata rejection'; END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_selected_reject BEFORE UPDATE ON yichen_local_files.{table} FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_selected_reject();")).unwrap();
        Self(client)
    }
}
impl Drop for RejectMetadata { fn drop(&mut self) { let _=self.0.batch_execute(
    "DROP TRIGGER IF EXISTS fixture_selected_reject ON yichen_local_files.staging; DROP TRIGGER IF EXISTS fixture_selected_reject ON yichen_local_files.private_control_reservations; DROP FUNCTION IF EXISTS yichen_local_files.fixture_selected_reject();"); }}
fn reject_shapes(f: &fixture::Fixture, op: &str) {
    for (sql, expected) in [
        ("UPDATE yichen_local_files.staging SET root_id='root' WHERE operation_id=$1", postgres::error::SqlState::CHECK_VIOLATION),
        ("UPDATE yichen_local_files.staging SET private_slot_operation=NULL WHERE operation_id=$1", postgres::error::SqlState::CHECK_VIOLATION),
        ("UPDATE yichen_local_files.staging SET private_slot_operation='missing',preparation_json=jsonb_set(preparation_json,'{selected_destination,slot,operation_id}','\"missing\"'),staging_json=jsonb_set(staging_json,'{selected_destination,slot,operation_id}','\"missing\"') WHERE operation_id=$1", postgres::error::SqlState::FOREIGN_KEY_VIOLATION),
        ("UPDATE yichen_local_files.staging SET preparation_json=preparation_json-'selected_destination' WHERE operation_id=$1", postgres::error::SqlState::CHECK_VIOLATION),
        ("UPDATE yichen_local_files.staging SET staging_json=staging_json||'{\"root\":null}' WHERE operation_id=$1", postgres::error::SqlState::CHECK_VIOLATION),
    ] {
        let mut client=f.connect_file(); let mut tx=client.transaction().unwrap();
        let error=tx.execute(sql,&[&op]).unwrap_err(); assert_eq!(error.code(),Some(&expected));
    }
}
fn stop(manager: Arc<LocalFileManager>) -> serde_json::Value {
    let lifetime=manager.native_lifecycle(); lifetime.request_stop(); let start=Instant::now();
    assert!(lifetime.wait_until_terminal(Instant::now()+Duration::from_secs(5))); assert!(lifetime.actual_exit());
    let us=start.elapsed().as_micros(); drop(manager); let until=Instant::now()+Duration::from_secs(3);
    loop { let snapshot=lifetime.snapshot().unwrap(); if snapshot.host_io_threads==0 && snapshot.host_supervisor_threads==0 {
        return serde_json::json!({"actual_exit_us":us,"host_io_threads":0,"host_supervisor_threads":0}); }
        assert!(Instant::now()<until); std::thread::sleep(Duration::from_millis(10)); }
}

#[test]
#[ignore = "normal same-version worker, isolated owned PG and root-outside synthetic sibling selections"]
fn selected_destination_uses_original_staging_slot_fifo_and_receipt() {
    let mut f=fixture::Fixture::for_selected_destination();
    let one=f.root.join("selected-one"); let two=f.root.join("selected-two"); let three=f.root.join("selected-three");
    let unknown_parent=f.root.join("unknown-slot");
    for dir in [&one,&two,&three,&unknown_parent] { fs::create_dir(dir).unwrap(); assert!(dir.starts_with(&f.root)); }
    fs::write(f.files.join("empty-source.bin"), []).unwrap();
    let executable=PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("same-version normal worker"));
    assert!(executable.is_absolute()&&executable.is_file());
    let real=f.authorization.clone(); let owner=local_actor(&real); let remote=member(&real); let limits=FileTransferLimits::default();
    let manager=Arc::new(LocalFileManager::new_with_worker(f.store(),real.clone(),f.binding(),FileWorkerConfig::production(executable.clone())).unwrap());
    *real.manager.lock().unwrap()=Arc::downgrade(&manager);
    // The trusted fixture host already captured its actual A1 source at startup.
    let captured_source=manager.shared_source_binding().unwrap();
    assert_eq!(captured_source.workspace_id.as_deref(),Some(real.workspace.as_str())); assert_eq!(captured_source.version,1);
    let mut connected=f.connected();
    let drive=yichen_file_native::LogicalDrive::new(b'I').unwrap();
    connected.source=yichen_file_native::resolve_logical_drive(drive).unwrap().source;
    let root=manager.configure_root(&owner,"bind","root",&connected,false,None,false).unwrap();
    assert_eq!(root.source_kind,RootSourceKind::LegacySubtree); assert!(!root.published);
    // Substitute only this owned fixture source for a discovered mapped drive.
    let mut mapped=root.clone(); mapped.source_kind=RootSourceKind::MappedDrive;
    let mapped_json=serde_json::to_value(&mapped).unwrap();
    assert_eq!(f.connect_file().execute("UPDATE yichen_local_files.roots SET binding_json=$2 WHERE root_id=$1",&[&root.root_id,&mapped_json]).unwrap(),1);
    let stored_source: RootBinding=serde_json::from_value(f.connect_file().query_one(
        "SELECT binding_json FROM yichen_local_files.roots WHERE root_id=$1",&[&root.root_id]).unwrap().get(0)).unwrap();
    assert_eq!(stored_source,mapped,"registration and the A1 projection consume this same persisted root binding");
    let source_binding=bind_source_directory(&manager,&owner,"bind-source",497);
    let source_target=source_binding.target.as_ref().unwrap();
    assert_eq!(source_target.root_security_generation,root.security_generation);
    assert_eq!(source_target.definition_version,root.definition_version);
    assert!(matches!(manager.enter_published_directory(&remote,&source_target.directory_anchor,499),Err(FileError::Denied)),"registration is not a grant");
    grant_source(&real,source_target,"selected-source-grant");
    let body=entry(&manager,&remote,&source_target.directory_anchor,"body.bin"); let selected=selection(&real,&body);
    let started=Instant::now(); let root_count=count(&f,"roots"); let anchors=count(&f,"entity_anchors");
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&remote,&one,"denied.bin","remote-selected",&selected,limits,504),Err(FileError::Denied)));
    fs::write(one.join("existing.bin"),b"preserved").unwrap();
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&one,"existing.bin","existing",&selected,limits,504),Err(FileError::Conflict)));
    assert_eq!(count(&f,"staging"),0); assert_eq!(count(&f,"private_control_reservations"),0);
    let mut sink=manager.prepare_selected_download_receiver_durable(&owner,&one,"new.bin","selected-original",&selected,limits,505).unwrap();
    let prepared=manager.lookup_download_preparation(&owner,"selected-original").unwrap();
    assert_eq!(prepared.state,DownloadPreparationState::Prepared);
    let slot=prepared.selected_slot.as_ref().unwrap(); assert_eq!(slot.state,"bound");
    assert_eq!(slot.receipt.as_ref().unwrap().state,LocalFileEffectState::Applied);
    assert_eq!(count(&f,"private_control_reservations"),1); assert_eq!(count(&f,"roots"),root_count); assert_eq!(count(&f,"entity_anchors"),anchors);
    let path=stage_path(&f,"selected-original"); assert!(path.starts_with(&one)); assert_eq!(fs::metadata(&path).unwrap().len(),0);
    reject_shapes(&f,"selected-original");
    let metadata=stage_binding(&f,"selected-original"); assert!(metadata.get("root").is_none());
    let changed=DownloadPreparationSource { total_bytes:9,..selected.clone() };
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&one,"new.bin","selected-original",&changed,limits,506),Err(FileError::Conflict)));
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&two,"new.bin","selected-original",&selected,limits,506),Err(FileError::Conflict)));
    let (descriptor,guard)=bind(&f,&manager,&remote,&selected,"selected-original",&mut sink);
    let bytes=fs::read(f.files.join("body.bin")).unwrap();
    let (((),local),commands)=yichen_file_worker::observe_worker_reads(|| observe_local_file_reads(|| {
        sink.write_chunk(&descriptor,&prepared.staging_id,0,&bytes[..4]).unwrap();
        sink.write_chunk(&descriptor,&prepared.staging_id,4,&bytes[4..]).unwrap();
    }));
    assert_eq!(local.selected_destination_walks,0); assert_eq!(commands.commands.drive_resolutions,0);
    assert_eq!(commands.commands.continuity_queries,0); assert_eq!(commands.commands.list_requests,0);
    let receipt=sink.commit(CommitRequest { descriptor:&descriptor,staging_id:&prepared.staging_id,sha256:&sha(&bytes) },&context(&real),guard.as_ref()).unwrap();
    let recovered=manager.lookup_download_receipt(&owner,&prepared.staging_id,&descriptor,&context(&real),guard.as_ref()).unwrap().unwrap();
    assert_eq!(receipt,recovered); assert_eq!(fs::read(one.join("new.bin")).unwrap(),bytes); assert!(!path.exists());
    drop(sink); drop(guard);
    let empty_entry=entry(&manager,&remote,&source_target.directory_anchor,"empty-source.bin"); let empty_selection=selection(&real,&empty_entry);
    let mut empty=manager.prepare_selected_download_receiver_durable(&owner,&two,"empty.bin","selected-empty",&empty_selection,limits,506).unwrap();
    let empty_id=empty.staging_id().to_owned(); let (empty_descriptor,empty_guard)=bind(&f,&manager,&remote,&empty_selection,"selected-empty",&mut empty);
    let empty_receipt=empty.commit(CommitRequest { descriptor:&empty_descriptor,staging_id:&empty_id,sha256:&sha(&[]) },&context(&real),empty_guard.as_ref()).unwrap();
    assert_eq!(fs::metadata(two.join("empty.bin")).unwrap().len(),0); assert_eq!(empty_receipt.sha256,sha(&[]));
    let empty_intent=NativeReceiveIntent { source:empty_selection,operation:"selected-empty".into(),stage:empty_id.clone() };
    assert!(matches!(manager.retire_unfinished_receiver(&owner,"selected-empty",&empty_id,&empty_intent,DISCONNECTION_RETENTION_MS+1000),Err(FileError::Conflict)));
    drop(empty); drop(empty_guard);

    // The original selected slot is reused from bounded metadata, not by a
    // filesystem search or by creating a second catalog root.
    let pending=manager.prepare_selected_download_receiver_durable(&owner,&two,"pending.bin","selected-reopen",&selected,limits,507).unwrap();
    let pending_id=pending.staging_id().to_owned(); let pending_path=stage_path(&f,"selected-reopen");
    assert!(pending_path.starts_with(&one)); assert_eq!(count(&f,"private_control_reservations"),1);
    drop(pending); wait_release(&pending_path);
    let first_exit=stop(manager);
    let manager=Arc::new(LocalFileManager::new_with_worker(f.store(),real.clone(),f.binding(),FileWorkerConfig::production(executable)).unwrap());
    *real.manager.lock().unwrap()=Arc::downgrade(&manager);
    let pending=manager.reopen_download_preparation(&owner,"selected-reopen",&selected).unwrap();
    assert_eq!(pending.staging_id(),pending_id); drop(pending); wait_release(&pending_path);

    // No registered slot may be reused while its exact native entity is
    // unavailable. A new slot is allowed only inside this selected parent.
    let old_slot=path.parent().unwrap().to_path_buf(); let moved=one.join("owned-slot-held-aside");
    wait_move(&old_slot,&moved);
    let rollback=RejectMetadata::new(&f,"slot-unknown",true);
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&unknown_parent,"pending.bin","slot-unknown",&selected,limits,508),Err(FileError::EffectUncertain)));
    drop(rollback);
    let slot_unknown=manager.lookup_download_preparation(&owner,"slot-unknown").unwrap();
    assert_eq!(slot_unknown.state,DownloadPreparationState::Preparing); assert!(slot_unknown.sink_object.is_none());
    let unknown_slot=slot_unknown.selected_slot.as_ref().unwrap(); assert_eq!(unknown_slot.state,"reserved");
    assert!(manager.lookup_effect(&owner,&unknown_slot.operation_id).unwrap().is_some());
    let before=count(&f,"staging"); let reservations=count(&f,"private_control_reservations");
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&unknown_parent,"pending.bin","slot-unknown",&selected,limits,509),Err(FileError::EffectUncertain)));
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&unknown_parent,"other.bin","other-slot-op",&selected,limits,509),Err(FileError::EffectUncertain)));
    assert_eq!(count(&f,"staging"),before); assert_eq!(count(&f,"private_control_reservations"),reservations);
    wait_move(&moved,&old_slot);

    let rollback=RejectMetadata::new(&f,"stage-unknown",false);
    assert!(matches!(manager.prepare_selected_download_receiver_durable(&owner,&three,"unknown.bin","stage-unknown",&selected,limits,510),Err(FileError::IntakeUncertain)));
    drop(rollback);
    let stage_unknown=manager.lookup_download_preparation(&owner,"stage-unknown").unwrap();
    assert_eq!(stage_unknown.state,DownloadPreparationState::Preparing);
    assert_eq!(stage_unknown.selected_slot.as_ref().unwrap().state,"bound");
    let before=count(&f,"staging");
    assert!(matches!(manager.reopen_download_preparation(&owner,"stage-unknown",&selected),Err(FileError::EffectUncertain)));
    assert_eq!(count(&f,"staging"),before);

    // The same selected destination retains the original exact retirement
    // effect/physical writer boundary, rather than exposing path deletion.
    let cache=manager.prepare_selected_download_receiver_durable(&owner,&two,"unused.bin","retire-selected",&selected,limits,511).unwrap();
    let cache_id=cache.staging_id().to_owned(); let cache_path=stage_path(&f,"retire-selected");
    let intent=NativeReceiveIntent { source:selected.clone(),operation:"retire-selected".into(),stage:cache_id.clone() };
    let loss=manager.observe_receiver_connection(&owner,"retire-selected",&cache_id,&intent,600).unwrap();
    assert!(manager.retire_unfinished_receiver(&owner,"retire-selected",&cache_id,&intent,
        loss.first_disconnected_at_unix_ms.unwrap()+DISCONNECTION_RETENTION_MS).is_err());
    drop(cache); wait_release(&cache_path);
    let retired=manager.retire_unfinished_receiver(&owner,"retire-selected",&cache_id,&intent,
        loss.first_disconnected_at_unix_ms.unwrap()+DISCONNECTION_RETENTION_MS+1000).unwrap();
    assert_eq!(retired.receipt.as_ref().unwrap().state,LocalFileEffectState::Applied); assert!(!cache_path.exists());

    // Owner rebind advances the root epoch and invalidates the old source loc.
    // The private slot's creation generation remains historical, not its identity.
    let private_root=manager.configure_root(&owner,"source-rebind","root",&connected,false,Some(root.security_generation),true).unwrap();
    assert_eq!(private_root.source_kind,RootSourceKind::MappedDrive); assert!(!private_root.published);
    assert!(private_root.security_generation>root.security_generation);
    assert!(manager.transfer_source(&remote,&selected.entry_ref,&selected.expected_revision,limits,512).is_err(),"the old source reference cannot follow a new root epoch");
    let retired_source=manager.lookup_directory_binding(&owner,"bind-source").unwrap().unwrap();
    assert_eq!(retired_source.effect,source_binding.effect);
    assert_eq!(retired_source.catalog_state,LocalFileDirectoryCatalogState::Retired); assert!(retired_source.target.is_none());
    assert_eq!(count(&f,"roots"),root_count); assert_eq!(count(&f,"entity_anchors"),anchors);
    let with_private=manager.configure_private_control(&owner,"0","root").unwrap();
    assert_eq!(with_private.security_generation,private_root.security_generation);
    let private_receipt=manager.lookup_effect(&owner,"0").unwrap().unwrap();
    assert_eq!(private_receipt.state,LocalFileEffectState::Applied);
    let current=manager.configure_root(&owner,"advance-root-epoch","root",&connected,false,Some(with_private.security_generation),true).unwrap();
    assert_eq!(current.source_kind,RootSourceKind::MappedDrive); assert!(!current.published);
    assert!(current.security_generation>with_private.security_generation);
    assert_eq!(current.private_control,with_private.private_control);
    assert_eq!(manager.lookup_effect(&owner,"0").unwrap().unwrap(),private_receipt);
    assert_eq!(count(&f,"entity_anchors"),anchors,"root rebind and private control do not fabricate source locs");
    let current_source_binding=bind_source_directory(&manager,&owner,"bind-source-current",512);
    let current_source_target=current_source_binding.target.as_ref().unwrap();
    assert_ne!(current_source_target.directory_anchor,source_target.directory_anchor);
    assert_eq!(current_source_target.root_security_generation,current.security_generation);
    assert_eq!(current_source_target.definition_version,current.definition_version);
    let current_anchors=count(&f,"entity_anchors");
    assert_eq!(current_anchors,anchors+1,"only the formal current-epoch registration adds a source loc");
    grant_source(&real,current_source_target,"selected-source-current-grant");
    let body=entry(&manager,&remote,&current_source_target.directory_anchor,"body.bin"); let selected=selection(&real,&body);
    let mut reuse=manager.prepare_selected_download_receiver_durable(&owner,&three,"from-bound.bin","bound-slot-reuse",&selected,limits,512).unwrap();
    let reuse_path=stage_path(&f,"bound-slot-reuse"); assert!(reuse_path.starts_with(&f.files));
    let original=manager.lookup_download_preparation(&owner,"bound-slot-reuse").unwrap();
    assert_eq!(original.selected_slot.as_ref().unwrap().operation_id,"0");
    let before=count(&f,"private_control_reservations");
    let (desc,guard)=bind(&f,&manager,&remote,&selected,"bound-slot-reuse",&mut reuse);
    reuse.write_chunk(&desc,&original.staging_id,0,&bytes[..4]).unwrap(); reuse.write_chunk(&desc,&original.staging_id,4,&bytes[4..]).unwrap();
    let reused_receipt=reuse.commit(CommitRequest { descriptor:&desc,staging_id:&original.staging_id,sha256:&sha(&bytes) },&context(&real),guard.as_ref()).unwrap();
    drop(reuse); drop(guard); assert_eq!(fs::read(three.join("from-bound.bin")).unwrap(),bytes);
    assert_eq!(count(&f,"private_control_reservations"),before);
    let slot_reserved: serde_json::Value=f.connect_file().query_one("SELECT binding_json FROM yichen_local_files.private_control_reservations WHERE operation_id='0'",&[]).unwrap().get(0);
    assert_eq!(slot_reserved["root_generation"],serde_json::json!(with_private.security_generation));
    let original_root_json=serde_json::to_value(&current).unwrap();
    let check=manager.prepare_selected_download_receiver_durable(&owner,&three,"check-bound.bin","bound-slot-check",&selected,limits,513).unwrap();
    let check_path=stage_path(&f,"bound-slot-check"); drop(check); wait_release(&check_path);
    let mut rolled=original_root_json.clone(); rolled["security_generation"]=1.into();
    f.connect_file().execute("UPDATE yichen_local_files.roots SET security_generation=1,binding_json=$1 WHERE root_id='root'",&[&rolled]).unwrap();
    assert!(manager.reopen_download_preparation(&owner,"bound-slot-check",&selected).is_err());
    f.connect_file().execute("UPDATE yichen_local_files.roots SET security_generation=$1,binding_json=$2 WHERE root_id='root'",
        &[&i64::try_from(current.security_generation).unwrap(),&original_root_json]).unwrap();
    let bound_slot=check_path.parent().unwrap().to_path_buf(); let moved_bound=f.files.join("owned-bound-slot-held-aside");
    wait_move(&bound_slot,&moved_bound);
    let native_parent=yichen_file_native::NativeDirectory::open_trusted(&f.files).unwrap();
    let placeholder=native_parent.create_private_directory(bound_slot.file_name().unwrap().to_str().unwrap()).unwrap();
    assert!(manager.reopen_download_preparation(&owner,"bound-slot-check",&selected).is_err(),"same name cannot substitute private identity");
    drop(placeholder); drop(native_parent); fs::remove_dir(&bound_slot).unwrap(); wait_move(&moved_bound,&bound_slot);
    let check=manager.reopen_download_preparation(&owner,"bound-slot-check",&selected).unwrap(); drop(check); wait_release(&check_path);
    let parent=manager.enter_root(&owner,"root",700).unwrap();
    let later=manager.mutate(&owner,&LocalFileMutationRequest { operation_id:"after-selected-unknown".into(),
        mutation:LocalFileMutation::CreateFile { parent_ref:parent.entry_ref,name:"later.bin".into() } },701).unwrap();
    assert_eq!(later.state,LocalFileEffectState::Applied);
    assert_eq!(manager.lookup_effect(&owner,"0").unwrap().unwrap(),private_receipt);
    assert_eq!(count(&f,"roots"),root_count); assert_eq!(count(&f,"entity_anchors"),current_anchors);
    assert_eq!(fs::read(one.join("existing.bin")).unwrap(),b"preserved");
    let second_exit=stop(manager);
    f.postgres.stop(StopReason::UserRequest).unwrap(); assert!(!f.root.join("cluster/postmaster.pid").exists());
    let raw=serde_json::json!({"scope":"normal same-version native-owner creation-only selected destinations; no UI/Host listener/SMB",
        "first_receipt":receipt,"empty_receipt":empty_receipt,"reused_bound_receipt":reused_receipt,"roots":root_count,"anchors":current_anchors,
        "source_binding":source_binding,"retired_source_binding":retired_source,"current_source_binding":current_source_binding,
        "private_slot_creation_generation":with_private.security_generation,"current_root_generation":current.security_generation,
        "slot_unknown":{"operation":unknown_slot.operation_id,"slot_state":unknown_slot.state,"stage_state":slot_unknown.state},
        "stage_unknown":{"operation":stage_unknown.operation_id,"state":stage_unknown.state},
        "retired":retired.receipt,"original_slot_reservation":slot_reserved,"later_fifo":later,
        "body_write_command_scope":{"ipc_requests":commands.ipc_requests,"commands":commands.commands,
            "selected_destination_walks":local.selected_destination_walks,"includes_current_source_guard":true},
        "workflow_us":started.elapsed().as_micros(),"first_exit":first_exit,"second_exit":second_exit,"owned_pg_stopped":true});
    let output=f.root.join("selected-destination-results.json"); fs::write(&output,serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
    println!("F3 selected destination raw: {}",output.display());
}
