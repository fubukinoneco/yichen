use super::*;
use std::os::windows::ffi::OsStringExt;
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, DISCONNECTION_RETENTION_MS};

fn children(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, now: u64) -> Vec<LocalFileEntryView> {
    manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None, page_size: 64 }, now).unwrap().entries
}
pub(super) fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, name: &str, now: u64) -> LocalFileEntryView {
    children(manager, actor, parent, now).into_iter().find(|row| row.display_name == name).unwrap()
}
fn sharing(operation: &str, directory: &LocalFileEntryView, action: LocalFileDirectorySharingAction) -> LocalFileDirectorySharingRequest {
    LocalFileDirectorySharingRequest { operation_id: operation.into(), directory_ref: directory.entry_ref.clone(),
        expected_revision: directory.revision.clone(), action }
}
fn wait_writer_release(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => { drop(file); return; }
            Err(error) if error.raw_os_error() == Some(32) && Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("owned stage writer release: {error}"),
        }
    }
}
pub(super) fn stop(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u128) {
    let lifecycle = manager.native_lifecycle();
    lifecycle.request_stop(); let begun = Instant::now();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); let elapsed = begun.elapsed().as_micros(); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|value| value.host_io_threads != 0 || value.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "host owned IO did not finish after last native client");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifecycle, elapsed)
}
struct ReceiverIntent { source: DownloadPreparationSource, operation: String, stage: String }
impl UnfinishedReceiverRetirementAuthority for ReceiverIntent {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        if expected.download_source.as_ref() != Some(&self.source) || expected.upload_source.is_some()
            || expected.original_operation_id != self.operation || expected.staging_id != self.stage { return Err(FileError::Denied); }
        decision(&ReceiverRetirementEvidence::NativeDownload { source: self.source.clone(), connection: NativeReceiverConnectionState::Disconnected })
    }
}
struct QualifiedSource { source: Mutex<LocalFileTransferSource>, descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext }
impl AuthorizationGuard for QualifiedSource {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor, _: AuthorizationPoint) -> Result<(), CoreError> {
        if *context != self.context || *descriptor != self.descriptor { return Err(CoreError::AuthorizationDenied); }
        self.source.lock().unwrap().qualify_current_read(&descriptor.source).map_err(|_| CoreError::AuthorizationDenied)
    }
}

#[test]
#[ignore = "one synthetic real A1/PG + normal5 worker flow; no fault kill, SMB, renderer or signed Host"]
fn subtree_stop_view_release_commit_reservation_and_outbound_original_recovery() {
    let mut fixture = fixture::Fixture::for_sharing_views();
    let zone = fixture.files.join("zone"); fs::create_dir(&zone).unwrap();
    let inside = zone.join("inside"); fs::create_dir(&inside).unwrap(); fs::write(inside.join("source.bin"), b"abcdefgh").unwrap();
    let sibling_path = fixture.files.join("sibling"); fs::create_dir(&sibling_path).unwrap(); fs::write(sibling_path.join("source.bin"), b"abcdefgh").unwrap();
    fs::write(fixture.files.join("selected-upload.bin"), b"abcdefgh").unwrap();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let original_context = AuthenticatedTransferContext { source_id: fixture.authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone() },
        session_binding: "4".repeat(32), connection_epoch: 1 };
    let cold_store = fixture.store();
    assert!(cold_store.native_transfer_operation_ids_for_owner(&owner, None, 64).unwrap().is_empty());
    assert_eq!(cold_store.native_transfer_operation_ids_for_owner(&actor, None, 64), Err(FileError::Denied)); drop(cold_store);
    let auth = Arc::new(PublicationAuthorization { current: fixture.authorization.clone(), reject_projection: AtomicBool::new(false),
        lose_reply: AtomicBool::new(false), catalog_available: AtomicBool::new(true), blocked_projection_operation: Mutex::new(None), ack_gate: Mutex::new(None) });
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal5 worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), auth.clone(), fixture.binding(), FileWorkerConfig::production(executable.clone())).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let now = 80_000_000;
    let bound = manager.configure_root(&owner, "bind", "root", &fixture.connected(), false, None, false).unwrap();
    manager.configure_private_control(&owner, "private", "root").unwrap();
    let published_root = manager.publish_root(&owner, &LocalFilePublishRootRequest { operation_id: "root.publish".into(), root_id: "root".into(),
        expected_generation: bound.security_generation, shared_display_name: "Public fixture".into() }).unwrap();
    assert_eq!(published_root.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let root_target = published_root.target.unwrap();
    let grant = snapshot(&root_target); fixture.authorization.set_member_policy(grant.clone(), "grant.root");
    let owner_root = manager.enter_root(&owner, "root", now).unwrap();
    let owner_zone = child(&manager, &owner, &owner_root, "zone", now + 1);
    let owner_inside = child(&manager, &owner, &owner_zone, "inside", now + 2);
    let child_receipt = manager.publish_directory(&owner, &request("child.publish", &owner_inside), now + 3).unwrap();
    let child_target = child_receipt.target.unwrap();
    let remote_inside = manager.enter_published_directory(&actor, &child_target.directory_anchor, now + 4).unwrap();
    let remote_file = child(&manager, &actor, &remote_inside, "source.bin", now + 5);
    let mut remote_source = manager.transfer_source(&actor, &remote_file.entry_ref, &remote_file.revision, FileTransferLimits::default(), now + 6).unwrap();
    let remote_object = remote_source.describe().unwrap().object;
    remote_source.qualify_current_read(&remote_object).unwrap();
    let (mut remote_sink, remote_sink_descriptor) = held_sink(&manager, &actor, &remote_inside, &remote_object, "remote.stage", now + 6);
    remote_sink.qualify_current_write(&remote_sink_descriptor, remote_sink.staging_id(), &original_context).unwrap();
    let owner_file = child(&manager, &owner, &owner_inside, "source.bin", now + 7);
    let mut owner_source = manager.transfer_source(&owner, &owner_file.entry_ref, &owner_file.revision, FileTransferLimits::default(), now + 8).unwrap();
    let owner_object = owner_source.describe().unwrap().object;
    let (mut owner_sink, owner_sink_descriptor) = held_sink(&manager, &owner, &owner_inside, &owner_object, "owner.stage", now + 8);
    let remote_root = manager.enter_root(&actor, "root", now + 9).unwrap();
    let remote_sibling = child(&manager, &actor, &remote_root, "sibling", now + 10);
    let sibling_file = child(&manager, &actor, &remote_sibling, "source.bin", now + 11);
    let mut sibling_source = manager.transfer_source(&actor, &sibling_file.entry_ref, &sibling_file.revision, FileTransferLimits::default(), now + 12).unwrap();
    let sibling_object = sibling_source.describe().unwrap().object;
    let checkpoint_descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: original_context.source_id.clone(), transfer_id: "old-descendant-task".into(), idempotency_key: "old-descendant-proof".into() },
        direction: TransferDirection::Download, source: remote_object.clone(), sink: TransferObjectRef { domain: "system.local_file_manager".into(),
            object_id: "client-stage".into(), version: "client-parent".into(), binding_generation: 1 }, total_bytes: 8, chunk_bytes: 4,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    checkpoint_descriptor.validate().unwrap();
    let checkpoint = remote_source.register_published_source_checkpoint(&original_context, &checkpoint_descriptor, &"a".repeat(64), now + 13).unwrap();
    let before_performance = samples_with_source_queries(&manager, &actor, &child_target, "normal5-before-stop", 0);
    let mut accepted = false;
    remote_source.with_download_acceptance(&original_context, &checkpoint_descriptor, Some(&"6".repeat(64)), || { accepted = true; Ok(()) }).unwrap(); assert!(accepted);

    let a = manager.open_browse_view(&owner, now + 14).unwrap(); let b = manager.open_browse_view(&owner, now + 14).unwrap();
    // Logical-drive strings only. No choice is resolved or opened outside the fixture.
    let a_choices = manager.discover_roots_in_browse_view(&owner, &a, now + 14).unwrap();
    let b_choices = manager.discover_roots_in_browse_view(&owner, &b, now + 14).unwrap();
    assert!(!a_choices.is_empty() && a_choices.len() == b_choices.len());
    assert!(a_choices.iter().all(|a| b_choices.iter().all(|b| a.root_id != b.root_id)));
    let selector = LocalFilePublishedEntrySelector::Root { root_id: "root".into(), security_generation: bound.security_generation };
    let a_root = manager.enter_published_entry_in_browse_view(&owner, &selector, &a, now + 15).unwrap();
    let b_root = manager.enter_published_entry_in_browse_view(&owner, &selector, &b, now + 15).unwrap();
    let a_request = LocalFileListRequest { directory_ref: a_root.entry_ref.clone(), cursor: None, page_size: 1 };
    let a_page = manager.list_in_browse_view(&owner, &a_request, &a, now + 16).unwrap(); assert!(a_page.next_cursor.is_some());
    assert_eq!(manager.close_browse_view(&actor, &a, now + 17), Err(FileError::Denied));
    manager.close_browse_view(&owner, &a, now + 17).unwrap();
    assert!(matches!(manager.list_in_browse_view(&owner, &a_request, &a, now + 18), Err(FileError::StaleReference)));
    assert_eq!(manager.read_preview(&owner, &a_root.entry_ref, &a_root.revision, 4, now + 18), Err(FileError::Denied));
    assert!(matches!(manager.enter_choice_in_browse_view(&owner, &a_choices[0].root_id, &b, now + 18), Err(FileError::StaleReference)),
        "closed view's choice is removed before any native root resolution");
    assert!(matches!(manager.list_in_browse_view(&owner, &LocalFileListRequest {
        directory_ref: b_root.entry_ref.clone(), cursor: a_page.next_cursor, page_size: 1 }, &b, now + 18), Err(FileError::Denied)),
        "closed view's cursor cannot be used by another live view");
    manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: b_root.entry_ref.clone(), cursor: None, page_size: 64 }, &b, now + 18).unwrap();
    assert_eq!(owner_source.read_chunk(&owner_object, 0, 4).unwrap(), b"abcd", "view close cannot release an accepted held source");

    *auth.blocked_projection_operation.lock().unwrap() = Some("zone.stop".into());
    let pending_stop = manager.set_directory_sharing(&owner, &sharing("zone.stop", &owner_zone, LocalFileDirectorySharingAction::Stop), now + 19).unwrap();
    assert_eq!(pending_stop.catalog_state, LocalFileDirectoryCatalogState::Pending);
    let pending = manager.pending_publications(&owner, &LocalFilePendingPublicationsRequest { after: None, page_size: 64 }).unwrap();
    assert_eq!(pending.pending.len(), 1); assert_eq!(pending.pending[0].kind, LocalFilePublicationKind::DirectoryStop);
    assert!(remote_source.qualify_current_read(&remote_object).is_err(), "file-applied stop blocks before the catalog ACK");
    *auth.blocked_projection_operation.lock().unwrap() = None;
    let stopped = manager.lookup_directory_sharing(&owner, &pending.pending[0].operation_id).unwrap().unwrap();
    assert_eq!(stopped.effect.state, LocalFileEffectState::Applied); assert_eq!(stopped.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert!(stopped.stopped);
    assert!(matches!(manager.list(&actor, &LocalFileListRequest { directory_ref: remote_inside.entry_ref.clone(), cursor: None, page_size: 64 }, now + 20), Err(FileError::Denied)));
    assert!(remote_source.qualify_current_read(&remote_object).is_err());
    assert!(remote_source.read_chunk(&remote_object, 0, 4).is_err());
    assert!(remote_sink.qualify_current_write(&remote_sink_descriptor, remote_sink.staging_id(), &original_context).is_err());
    let stage = remote_sink.staging_id().to_owned(); assert!(remote_sink.write_chunk(&remote_sink_descriptor, &stage, 4, b"efgh").is_err());
    let mut wrongly_accepted = false;
    assert!(remote_source.with_download_acceptance(&original_context, &checkpoint_descriptor, Some(&"6".repeat(64)), || { wrongly_accepted = true; Ok(()) }).is_err()); assert!(!wrongly_accepted);
    assert!(manager.reopen_published_file_source(&actor, &original_context, &checkpoint, FileTransferLimits::default(), now + 20).is_err());
    assert_eq!(owner_source.read_chunk(&owner_object, 0, 4).unwrap(), b"abcd");
    let own_stage = owner_sink.staging_id().to_owned(); owner_sink.write_chunk(&owner_sink_descriptor, &own_stage, 4, b"efgh").unwrap();
    assert_eq!(sibling_source.read_chunk(&sibling_object, 0, 4).unwrap(), b"abcd");
    let visible = children(&manager, &actor, &remote_root, now + 21);
    assert!(visible.iter().all(|row| row.display_name != "zone")); assert!(visible.iter().any(|row| row.display_name == "sibling"));
    let entries_request = LocalFilePublishedEntriesRequest { after: None, page_size: 64 };
    assert!(manager.published_entries(&actor, &entries_request).unwrap().entries.iter().all(|row|
        row.selector != LocalFilePublishedEntrySelector::Directory { directory_anchor: child_target.directory_anchor.clone() }));
    fixture.authorization.set_member_policy(ServerAuthorizationSnapshot::default(), "remove-policy-before-restore");
    let restored = manager.set_directory_sharing(&owner, &sharing("zone.restore", &owner_zone, LocalFileDirectorySharingAction::Restore), now + 22).unwrap();
    assert_eq!(restored.catalog_state, LocalFileDirectoryCatalogState::Confirmed); assert!(!restored.stopped); assert_eq!(restored.sharing_revision, 2);
    assert!(manager.published_entries(&actor, &entries_request).unwrap().entries.is_empty(), "restore never copies an old grant");
    fixture.authorization.set_member_policy(grant, "current-policy-after-restore");
    assert!(remote_source.qualify_current_read(&remote_object).is_err(), "new stop/restore ancestry invalidates pre-boundary proofs");
    let after_performance = samples_with_source_queries(&manager, &actor, &child_target, "normal5-after-restore", 0);
    assert_eq!(before_performance["fields"], after_performance["fields"]);
    let unpublished = manager.publish_directory(&owner, &request("zone.explicit-publish", &owner_zone), now + 23).unwrap();
    assert_eq!(unpublished.catalog_state, LocalFileDirectoryCatalogState::Confirmed, "restored unregistered boundary can be explicitly published later");
    let now = now + 300_024;
    let refreshed = manager.refresh_browse_directory(&owner, &b, now).unwrap();
    assert_eq!(refreshed.view.page_generation, 2); assert_ne!(refreshed.directory.entry_ref, b_root.entry_ref);
    manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: refreshed.directory.entry_ref.clone(), cursor: None, page_size: 64 }, &refreshed.view, now + 1).unwrap();
    manager.close_browse_view(&owner, &refreshed.view, now + 2).unwrap();

    // Original local selection association: no task status, path or secrets.
    let selected = manager.prepare_selected_file_source(&owner, "outbound.upload", &fixture.files.join("selected-upload.bin"), FileTransferLimits::default(), now + 24).unwrap();
    let selected_description = selected.describe().unwrap();
    let mut outbound_upload = NativeFileTransferRequestBinding { remote_source_id: original_context.source_id.clone(), server_id: "server-fixture".into(),
        tls_certificate_sha256: "d".repeat(64), actor: original_context.actor.clone(), request: TransferEnqueueRequest { operation_id: "outbound.upload".into(),
            resource: TransferResourceRequest::FileUpload { parent_ref: "a".repeat(64), name: "upload.bin".into(), overwrite: None,
                source: selected_description.object.clone(), total_bytes: 8 }, chunk_bytes: 4 }, descriptor: None };
    outbound_upload.request.validate().unwrap(); manager.bind_native_transfer_request(&owner, "outbound.upload", &outbound_upload).unwrap();
    let mut changed = outbound_upload.clone(); changed.tls_certificate_sha256 = "e".repeat(64);
    assert_eq!(manager.bind_native_transfer_request(&owner, "outbound.upload", &changed), Err(FileError::Conflict));
    let uploaded = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1, source_id: original_context.source_id.clone(),
        transfer_id: "upload-canonical".into(), idempotency_key: "outbound.upload".into() }, direction: TransferDirection::Upload,
        source: selected_description.object, sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "server-stage".into(),
            version: "parent".into(), binding_generation: 1 }, total_bytes: 8, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    manager.bind_native_transfer_descriptor(&owner, "outbound.upload", &uploaded).unwrap(); outbound_upload.descriptor = Some(uploaded);

    let fresh = manager.enter_published_directory(&actor, &child_target.directory_anchor, now + 25).unwrap();
    let source_entry = child(&manager, &actor, &fresh, "source.bin", now + 26);
    let source = manager.transfer_source(&actor, &source_entry.entry_ref, &source_entry.revision, FileTransferLimits::default(), now + 27).unwrap();
    let selected_download = DownloadPreparationSource { source_id: original_context.source_id.clone(), actor: original_context.actor.clone(),
        entry_ref: source_entry.entry_ref.clone(), expected_revision: source_entry.revision.clone(), total_bytes: 8 };
    let mut receiver = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files, "received.bin", "outbound.download",
        &selected_download, FileTransferLimits::default(), now + 28).unwrap();
    let receiver_stage = receiver.staging_id().to_owned();
    let mut outbound_download = NativeFileTransferRequestBinding { remote_source_id: original_context.source_id.clone(), server_id: "server-fixture".into(),
        tls_certificate_sha256: "d".repeat(64), actor: original_context.actor.clone(), request: TransferEnqueueRequest { operation_id: "outbound.download".into(),
            resource: TransferResourceRequest::FileDownload { entry_ref: source_entry.entry_ref.clone(), expected_revision: source_entry.revision.clone(),
                receiver: TransferReceiverIntent { preparation_id: receiver_stage.clone(), device_id: fixture.authorization.device.clone(),
                    storage_owner: fixture.authorization.owner_person.clone(), destination: receiver.sink_object().clone() } }, chunk_bytes: 4 }, descriptor: None };
    outbound_download.request.validate().unwrap(); manager.bind_native_transfer_request(&owner, "outbound.download", &outbound_download).unwrap();
    let download = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1, source_id: original_context.source_id.clone(),
        transfer_id: "download-canonical".into(), idempotency_key: "outbound.download".into() }, direction: TransferDirection::Download,
        source: source.describe().unwrap().object, sink: receiver.sink_object().clone(), total_bytes: 8, chunk_bytes: 4,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha(b"abcdefgh")) };
    let download_proof = source.register_published_source_checkpoint(&original_context, &download, &outbound_download.request_sha256().unwrap(), now + 29).unwrap();
    let mut wrong_size = download.clone(); wrong_size.total_bytes = 9;
    assert_eq!(manager.bind_native_transfer_descriptor(&owner, "outbound.download", &wrong_size), Err(FileError::Conflict));
    manager.bind_native_transfer_descriptor(&owner, "outbound.download", &download).unwrap(); outbound_download.descriptor = Some(download.clone());
    let guard = Arc::new(QualifiedSource { source: Mutex::new(source), descriptor: download.clone(), context: original_context.clone() });
    receiver.bind_download_descriptor(&download, &original_context, guard.clone()).unwrap();
    receiver.write_chunk(&download, &receiver_stage, 0, b"abcd").unwrap();
    receiver.write_chunk(&download, &receiver_stage, 4, b"efgh").unwrap();
    // Discard the confirmed reservation return, then recover by the original ID.
    receiver.reserve_download_commit(&download, &sha(b"abcdefgh"), &original_context).unwrap();
    let reservation = manager.lookup_download_preparation(&owner, "outbound.download").unwrap().commit_reservation.unwrap();
    assert_eq!(reservation.state, LocalFileEffectState::Prepared); assert_eq!(reservation.sha256, sha(b"abcdefgh"));
    let reserved_view = manager.lookup_effect(&owner, "outbound.download").unwrap().unwrap();
    assert_eq!(reserved_view.state, LocalFileEffectState::Prepared); assert!(reserved_view.accepted_sequence.is_none(), "reservation is not an admitted/completed effect");
    let authority = ReceiverIntent { source: selected_download.clone(), operation: "outbound.download".into(), stage: receiver_stage.clone() };
    let updated = manager.lookup_download_preparation(&owner, "outbound.download").unwrap().updated_at_unix_ms;
    assert!(matches!(manager.observe_receiver_connection(&owner, "outbound.download", &receiver_stage, &authority, updated + 1), Err(FileError::Conflict)));
    let raw: serde_json::Value = fixture.connect_file().query_one("SELECT staging_json FROM yichen_local_files.staging WHERE operation_id='outbound.download'", &[]).unwrap().get(0);
    let private = manager.known_root_views(&owner).unwrap(); assert_eq!(private.len(), 1);
    let persisted_root: RootBinding = serde_json::from_value(fixture.connect_file().query_one("SELECT binding_json FROM yichen_local_files.roots WHERE root_id='root'", &[]).unwrap().get(0)).unwrap();
    let stage_path = fixture.files.join(std::ffi::OsString::from_wide(&persisted_root.private_control.as_ref().unwrap().name_utf16)).join(raw["stage_name"].as_str().unwrap());
    assert_eq!(fs::metadata(&stage_path).unwrap().len(), 8);
    let mut restart_exclusions = Vec::new();
    for (operation, effect_state, queue_state) in [("reserved.queued", "prepared", "queued"), ("reserved.dispatched", "effect_started", "running")] {
        let mut extra = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files, &format!("{operation}.bin"), operation,
            &selected_download, FileTransferLimits::default(), now + 30).unwrap();
        let mut descriptor = download.clone(); descriptor.identity.idempotency_key = operation.into(); descriptor.identity.transfer_id = operation.into();
        descriptor.sink = extra.sink_object().clone();
        let extra_source = manager.transfer_source(&actor, &source_entry.entry_ref, &source_entry.revision, FileTransferLimits::default(), now + 30).unwrap();
        let extra_guard = Arc::new(QualifiedSource { source: Mutex::new(extra_source), descriptor: descriptor.clone(), context: original_context.clone() });
        extra.bind_download_descriptor(&descriptor, &original_context, extra_guard.clone()).unwrap();
        let extra_stage = extra.staging_id().to_owned();
        extra.write_chunk(&descriptor, &extra_stage, 0, b"abcd").unwrap();
        extra.write_chunk(&descriptor, &extra_stage, 4, b"efgh").unwrap();
        extra.reserve_download_commit(&descriptor, &sha(b"abcdefgh"), &original_context).unwrap();
        let mut sql = fixture.connect_file();
        let owner_binding: String = sql.query_one("SELECT actor_binding FROM yichen_local_files.staging WHERE operation_id=$1", &[&operation]).unwrap().get(0);
        let sequence: i64 = sql.query_one("UPDATE yichen_local_files.effect_sequence SET next_sequence=next_sequence+1 WHERE singleton=true RETURNING next_sequence-1", &[]).unwrap().get(0);
        // Persisted phase fixtures only: these do not claim a new native fault
        // or a dispatched write experiment. The original stage/effect are real.
        sql.execute("INSERT INTO yichen_local_files.effect_queue(sequence,actor_binding,operation_id,state) VALUES($1,$2,$3,$4)",
            &[&sequence, &owner_binding, &operation, &queue_state]).unwrap();
        sql.execute("UPDATE yichen_local_files.effects SET state=$3 WHERE actor_binding=$1 AND operation_id=$2",
            &[&owner_binding, &operation, &effect_state]).unwrap();
        drop(extra); drop(extra_guard);
        restart_exclusions.push((operation.to_owned(), extra_stage, effect_state.to_owned()));
    }
    drop(receiver); drop(guard); drop(selected); drop(owner_sink); drop(owner_source); drop(remote_sink); drop(remote_source); drop(sibling_source);
    wait_writer_release(&stage_path);
    let (first_lifecycle, first_exit_us) = stop(manager);

    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), auth.clone(), fixture.binding(), FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    assert_eq!(manager.lookup_native_transfer_request(&owner, "outbound.upload").unwrap(), outbound_upload);
    assert_eq!(manager.lookup_native_transfer_request(&owner, "outbound.download").unwrap(), outbound_download);
    assert_eq!(manager.native_transfer_operations(&owner, None, 64).unwrap(), vec!["outbound.download", "outbound.upload"]);
    let reservation = manager.lookup_download_preparation(&owner, "outbound.download").unwrap().commit_reservation.unwrap();
    assert_eq!(reservation.state, LocalFileEffectState::Prepared, "undispatched exact reservation survives bind_host recovery");
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "outbound.download", &receiver_stage, &authority,
        updated + 2 + DISCONNECTION_RETENTION_MS), Err(FileError::Conflict)));
    let mut recovered_states = Vec::new();
    for (operation, stage, old_state) in restart_exclusions {
        let current = manager.lookup_download_preparation(&owner, &operation).unwrap();
        let expected = if old_state == "prepared" { LocalFileEffectState::Rejected } else { LocalFileEffectState::ReconcileRequired };
        assert_eq!(current.commit_reservation.unwrap().state, expected);
        let intent = ReceiverIntent { source: selected_download.clone(), operation: operation.clone(), stage: stage.clone() };
        assert!(matches!(manager.retire_unfinished_receiver(&owner, &operation, &stage, &intent,
            current.updated_at_unix_ms + 1 + DISCONNECTION_RETENTION_MS), Err(FileError::Conflict)),
            "even local Rejected cannot turn a commit-requested download into disposable cache");
        recovered_states.push(serde_json::json!({"original_operation":operation,"phase_fixture":old_state,"restored_state":expected,"retirement_refused":true}));
    }
    let source = manager.reopen_published_file_source(&actor, &original_context, &download_proof, FileTransferLimits::default(), now + 31).unwrap();
    let guard = Arc::new(QualifiedSource { source: Mutex::new(source), descriptor: download.clone(), context: original_context.clone() });
    let mut receiver = manager.resume_download_receiver(&owner, &receiver_stage, &download, &original_context, guard.clone()).unwrap();
    receiver.reserve_download_commit(&download, &sha(b"abcdefgh"), &original_context).unwrap();
    let receipt = receiver.commit(CommitRequest { descriptor: &download, staging_id: &receiver_stage, sha256: &sha(b"abcdefgh") }, &original_context, guard.as_ref()).unwrap();
    assert_eq!(fs::read(fixture.files.join("received.bin")).unwrap(), b"abcdefgh");
    assert_eq!(manager.lookup_effect(&owner, "outbound.download").unwrap().unwrap().state, LocalFileEffectState::Applied);
    assert_eq!(receipt.identity, download.identity);
    assert!(matches!(manager.retire_unfinished_receiver(&owner, "outbound.download", &receiver_stage, &authority,
        updated + 3 + DISCONNECTION_RETENTION_MS), Err(FileError::Conflict)));
    let final_root = manager.enter_root(&owner, "root", now + 31).unwrap();
    let later = manager.mutate(&owner, &LocalFileMutationRequest { operation_id: "later".into(), mutation: LocalFileMutation::CreateFile {
        parent_ref: final_root.entry_ref, name: "later.bin".into() } }, now + 32).unwrap(); assert_eq!(later.state, LocalFileEffectState::Applied);
    drop(receiver); drop(guard);
    let (second_lifecycle, second_exit_us) = stop(manager);
    fixture.postgres.stop(StopReason::UserRequest).unwrap(); assert!(!fixture.root.join("cluster/postmaster.pid").exists());
    fs::write(fixture.root.join("sharing-view-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "scope":"normal5 worker/real A1/owned PG synthetic flow; not Desktop/picker/signed Host/UI/SMB",
        "stop":stopped,"restore":restored,"new_ancestor_blocks_old_proof":true,"native_owner_and_sibling_continue":true,
        "file_applied_pending_original_id_recovery":pending_stop,
        "old_ref_source_sink_and_acceptance_refused":true,"views_close_own_page_only":true,"ttl_refresh_new_generation":true,
        "logical_choices_only_indexed":a_choices.len(),"closed_view_choice_and_cursor_removed":true,
        "outbound_original_staging_id_not_operation":true,"outbound_descriptor_and_request_fixed":true,
        "cold_original_operation_metadata_no_worker":true,"commit_reserved_prepared_survives_new_manager":true,
        "commit_reservation_excludes_12h_retirement":true,"actual_received_bytes":8,"fifo_after_commit":later,
        "commit_requested_persisted_phase_fixtures":recovered_states,
        "before":before_performance,"after":after_performance,"actual_exit_us":[first_exit_us,second_exit_us],
        "host_threads":[{"io":first_lifecycle.snapshot().unwrap().host_io_threads,"supervisor":first_lifecycle.snapshot().unwrap().host_supervisor_threads},
            {"io":second_lifecycle.snapshot().unwrap().host_io_threads,"supervisor":second_lifecycle.snapshot().unwrap().host_supervisor_threads}],"postgres_stopped":true
    })).unwrap()).unwrap();
}
