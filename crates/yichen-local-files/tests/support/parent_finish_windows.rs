use super::*;

#[test]
#[ignore = "synthetic actual parent proof/A1 and original Finish metadata; no signed Host Finish or UI"]
fn original_parent_proof_and_durable_finish_intent() {
    let mut fixture = fixture::Fixture::for_sharing_views();
    let zone_path = fixture.files.join("zone"); fs::create_dir(&zone_path).unwrap();
    fs::create_dir(zone_path.join("inside")).unwrap();
    let selected_path = fixture.files.join("selected-upload.bin"); fs::write(&selected_path, b"abcdefgh").unwrap();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let auth = Arc::new(PublicationAuthorization { current: fixture.authorization.clone(), reject_projection: AtomicBool::new(false),
        lose_reply: AtomicBool::new(false), catalog_available: AtomicBool::new(true), blocked_projection_operation: Mutex::new(None), ack_gate: Mutex::new(None) });
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal5 worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), auth.clone(), fixture.binding(), FileWorkerConfig::production(executable.clone())).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let now = 90_000_000;
    let bound = manager.configure_root(&owner, "bind", "root", &fixture.connected(), false, None, false).unwrap();
    manager.configure_private_control(&owner, "private", "root").unwrap();
    let owner_root = manager.enter_root(&owner, "root", now).unwrap();
    let owner_zone = sharing_views::child(&manager, &owner, &owner_root, "zone", now + 1);
    let owner_inside = sharing_views::child(&manager, &owner, &owner_zone, "inside", now + 2);
    let published = manager.publish_directory(&owner, &request("child.publish", &owner_inside), now + 3).unwrap();
    let child_target = published.target.unwrap();
    fixture.authorization.set_member_policy(snapshot(&child_target), "grant.only-child");
    let remote_view = manager.open_browse_view(&actor, now + 4).unwrap();
    let remote_entry = manager.enter_published_entry_in_browse_view(&actor, &LocalFilePublishedEntrySelector::Directory {
        directory_anchor: child_target.directory_anchor.clone() }, &remote_view, now + 5).unwrap();
    assert!(matches!(manager.parent_browse_directory(&actor, &remote_view, now + 6), Err(FileError::Denied)),
        "child permission does not confer access to its real parent");
    manager.validate_browse_view(&actor, &remote_view, now + 7).unwrap();
    manager.list_in_browse_view(&actor, &LocalFileListRequest { directory_ref: remote_entry.entry_ref.clone(), cursor: None, page_size: 64 },
        &remote_view, now + 7).unwrap();

    let owner_view = manager.open_browse_view(&owner, now + 8).unwrap();
    manager.enter_published_entry_in_browse_view(&owner, &LocalFilePublishedEntrySelector::Root {
        root_id: "root".into(), security_generation: bound.security_generation }, &owner_view, now + 8).unwrap();
    assert!(matches!(manager.parent_browse_directory(&owner, &owner_view, now + 9), Err(FileError::NotFound)));
    let root_in_view = manager.refresh_browse_directory(&owner, &owner_view, now + 10).unwrap();
    let zone = manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: root_in_view.directory.entry_ref.clone(), cursor: None, page_size: 64 },
        &root_in_view.view, now + 11).unwrap().entries.into_iter().find(|row| row.display_name == "zone").unwrap();
    let zone_view = manager.navigate_browse_directory(&owner, &root_in_view.view, &zone.entry_ref, now + 12).unwrap();
    let inside = manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: zone_view.directory.entry_ref.clone(), cursor: None, page_size: 64 },
        &zone_view.view, now + 13).unwrap().entries.into_iter().find(|row| row.display_name == "inside").unwrap();
    let inside_view = manager.navigate_browse_directory(&owner, &zone_view.view, &inside.entry_ref, now + 14).unwrap();
    assert_eq!(manager.list(&owner, &LocalFileListRequest { directory_ref: zone_view.directory.entry_ref.clone(), cursor: None, page_size: 64 }, now + 15),
        Err(FileError::Denied), "the old parent ref was released, not reused for navigation");
    let parent = manager.parent_browse_directory(&owner, &inside_view.view, now + 15).unwrap();
    assert_eq!(parent.directory.display_name, "zone"); assert_eq!(parent.directory.revision, owner_zone.revision);
    assert_eq!(parent.view.page_generation, inside_view.view.page_generation + 1);
    let top = manager.parent_browse_directory(&owner, &parent.view, now + 16).unwrap();
    assert!(matches!(manager.parent_browse_directory(&owner, &top.view, now + 17), Err(FileError::NotFound)));

    let published_root = manager.publish_root(&owner, &LocalFilePublishRootRequest { operation_id: "root.publish".into(), root_id: "root".into(),
        expected_generation: bound.security_generation, shared_display_name: "Public fixture".into() }).unwrap();
    fixture.authorization.set_member_policy(snapshot(&published_root.target.unwrap()), "grant.current-root");
    let remote_parent = manager.parent_browse_directory(&actor, &remote_view, now + 18).unwrap();
    assert_eq!(remote_parent.directory.display_name, "zone");
    let remote_top = manager.parent_browse_directory(&actor, &remote_parent.view, now + 19).unwrap();
    assert_eq!(remote_top.directory.display_name, "Public fixture");
    assert!(matches!(manager.parent_browse_directory(&actor, &remote_top.view, now + 20), Err(FileError::NotFound)));
    manager.close_browse_view(&actor, &remote_top.view, now + 21).unwrap();
    manager.close_browse_view(&owner, &top.view, now + 21).unwrap();

    let selected = manager.prepare_selected_file_source(&owner, "outbound.upload", &selected_path, FileTransferLimits::default(), now + 22).unwrap();
    let source = selected.describe().unwrap();
    let binding = NativeFileTransferRequestBinding { remote_source_id: fixture.authorization.workspace.clone(), server_id: "server-fixture".into(),
        tls_certificate_sha256: "d".repeat(64), actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone() },
        request: TransferEnqueueRequest { operation_id: "outbound.upload".into(), resource: TransferResourceRequest::FileUpload {
            parent_ref: "a".repeat(64), name: "upload.bin".into(), overwrite: None, source: source.object.clone(), total_bytes: 8 }, chunk_bytes: 4 }, descriptor: None };
    manager.bind_native_transfer_request(&owner, "outbound.upload", &binding).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1, source_id: binding.remote_source_id.clone(),
        transfer_id: "upload-canonical".into(), idempotency_key: "outbound.upload".into() }, direction: TransferDirection::Upload,
        source: source.object, sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "server-stage".into(),
            version: "parent".into(), binding_generation: 1 }, total_bytes: 8, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let intent = NativeFileUploadFinishIntent { descriptor: descriptor.clone(), expected_revision: 7, sha256: sha(b"abcdefgh") };
    assert!(manager.lookup_native_upload_finish(&owner, "outbound.upload").unwrap().is_none());
    assert_eq!(manager.reserve_native_upload_finish(&owner, "outbound.upload", &intent), Err(FileError::Conflict),
        "an unbound source record is not enough to send Finish");
    manager.bind_native_transfer_descriptor(&owner, "outbound.upload", &descriptor).unwrap();
    let effects_before: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effects", &[]).unwrap().get(0);
    manager.reserve_native_upload_finish(&owner, "outbound.upload", &intent).unwrap();
    // Discard the first return and discover the exact immutable intent by its original ID.
    assert_eq!(manager.lookup_native_upload_finish(&owner, "outbound.upload").unwrap(), Some(intent.clone()));
    manager.reserve_native_upload_finish(&owner, "outbound.upload", &intent).unwrap();
    for mutation in [0, 1, 2] {
        let mut changed = intent.clone();
        match mutation { 0 => changed.sha256 = "e".repeat(64), 1 => changed.expected_revision += 1,
            _ => changed.descriptor.sink.object_id = "different-stage".into() }
        assert_eq!(manager.reserve_native_upload_finish(&owner, "outbound.upload", &changed), Err(FileError::Conflict));
    }
    assert_eq!(manager.lookup_native_upload_finish(&actor, "outbound.upload"), Err(FileError::Denied));
    let effects_after: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effects", &[]).unwrap().get(0);
    assert_eq!(effects_before, effects_after, "Finish metadata does not create a local effect or canonical task");
    let finish_rows: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.native_source_preparations WHERE transfer_finish_json IS NOT NULL", &[]).unwrap().get(0);
    assert_eq!(finish_rows, 1);
    drop(selected);
    let (first, first_us) = sharing_views::stop(manager);
    let restarted = Arc::new(LocalFileManager::new_with_worker(fixture.store(), auth, fixture.binding(), FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&restarted);
    assert_eq!(restarted.lookup_native_upload_finish(&owner, "outbound.upload").unwrap(), Some(intent.clone()));
    restarted.reserve_native_upload_finish(&owner, "outbound.upload", &intent).unwrap();
    let (second, second_us) = sharing_views::stop(restarted);
    fixture.postgres.stop(StopReason::UserRequest).unwrap();
    assert!(!fixture.root.join("cluster/postmaster.pid").exists());
    fs::write(fixture.root.join("parent-finish-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "scope":"normal5 strict native parent/current A1 and original outbound Finish metadata; no Host Finish dispatch, wire or UI",
        "parent_requires_own_current_permission":true,"old_parent_ref_released":true,"real_parent_snapshot_revision":parent.directory.revision,
        "root_has_no_physical_parent":true,"remote_root_alias":remote_top.directory.display_name,
        "finish_original_intent":intent,"finish_rows":finish_rows,"effect_rows_unchanged":effects_before==effects_after,
        "finish_changed_payload_conflict":true,"finish_unbound_descriptor_rejected":true,"new_manager_original_lookup":true,
        "first_actual_exit_us":first_us,"second_actual_exit_us":second_us,"first_exit":first.actual_exit(),"second_exit":second.actual_exit(),
        "host_threads":[{"io":first.snapshot().unwrap().host_io_threads,"supervisor":first.snapshot().unwrap().host_supervisor_threads},
            {"io":second.snapshot().unwrap().host_io_threads,"supervisor":second.snapshot().unwrap().host_supervisor_threads}],"owned_pg_stopped":true
    })).unwrap()).unwrap();
    println!("parent/Finish raw: {}", fixture.root.join("parent-finish-results.json").display());
}
