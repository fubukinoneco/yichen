use super::*;

fn assert_metadata_only(observed: &LocalFileReadObservation) {
    assert_eq!(observed.root_catalog_queries, 0);
    assert_eq!(observed.shared_source_queries, 0);
    assert_eq!(observed.directory_fact_queries, 0);
    assert_eq!(observed.directory_source_queries, 0);
    assert_eq!(observed.entry_leases_issued, 0);
    assert_eq!(observed.strict_directory_us, 0);
}

#[test]
#[ignore = "isolated synthetic A1/PG and prebuilt native worker; no installed App or user data"]
fn file_window_close_expiry_and_shortcuts_preserve_accepted_bytes_and_current_acl() {
    let fixture = fixture::Fixture::for_sharing_views();
    fs::write(fixture.files.join("window-source.bin"), b"abcdefgh").unwrap();
    for index in 0..6 { fs::create_dir(fixture.files.join(format!("shortcut-{index}"))).unwrap(); }
    let owner = local_actor(&fixture.authorization);
    let actor = member(&fixture.authorization);
    let authorization = Arc::new(PublicationAuthorization { current: fixture.authorization.clone(),
        reject_projection: AtomicBool::new(false), lose_reply: AtomicBool::new(false),
        catalog_available: AtomicBool::new(true), blocked_projection_operation: Mutex::new(None),
        ack_gate: Mutex::new(None) });
    let worker = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("prebuilt native file worker"));
    assert!(worker.is_absolute() && worker.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(),
        fixture.binding(), FileWorkerConfig::production(worker)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let bound = manager.configure_root(&owner, "window.bind", "root", &fixture.connected(), false, None, false).unwrap();
    manager.configure_private_control(&owner, "window.private", "root").unwrap();
    let published = manager.publish_root(&owner, &LocalFilePublishRootRequest {
        operation_id: "window.publish".into(), root_id: "root".into(),
        expected_generation: bound.security_generation, shared_display_name: "Window fixture".into(),
    }).unwrap();
    let target = published.target.unwrap();
    fixture.authorization.set_member_policy(snapshot(&target), "window.member.grant");
    let selector = LocalFilePublishedEntrySelector::Root { root_id: "root".into(),
        security_generation: bound.security_generation };
    let now = 80_000_000;
    let remote = manager.open_file_window(&actor, Some("remote-window"), now).unwrap();
    let root = manager.enter_published_entry_in_browse_view(&actor, &selector, &remote, now + 1).unwrap();
    let page = manager.list_in_browse_view(&actor, &LocalFileListRequest {
        directory_ref: root.entry_ref.clone(), cursor: None, page_size: 128,
    }, &remote, now + 2).unwrap();
    let file = page.entries.into_iter().find(|entry| entry.display_name == "window-source.bin").unwrap();
    let mut source = manager.transfer_source(&actor, &file.entry_ref, &file.revision,
        FileTransferLimits::default(), now + 3).unwrap();
    let object = source.describe().unwrap().object;
    let context = AuthenticatedTransferContext { source_id: fixture.authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(),
            device_id: fixture.authorization.device.clone() }, session_binding: "4".repeat(32), connection_epoch: 1 };
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity {
        protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION, source_id: context.source_id.clone(),
        transfer_id: "accepted-window-source".into(), idempotency_key: "accepted-window-source".into(),
    }, direction: TransferDirection::Download, source: object.clone(), sink: TransferObjectRef {
        domain: "fixture".into(), object_id: "independent-stage".into(), version: "1".into(), binding_generation: 1,
    }, total_bytes: 8, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let mut accepted = false;
    source.with_download_acceptance(&context, &descriptor, Some(&"6".repeat(64)), || {
        accepted = true; Ok(())
    }).unwrap();
    assert!(accepted);
    let (remote_shortcut, _) = manager.save_file_shortcut(&actor, &remote, &LocalFileShortcutSaveRequest {
        operation_id: "remote.shortcut.save".into(), directory_ref: root.entry_ref.clone(),
        expected_revision: root.revision.clone(), display_name: "Shared fixture".into(),
    }, now + 4).unwrap();
    manager.close_file_window(&actor, "remote-window", now + 5).unwrap();
    assert_eq!(manager.validate_browse_view(&actor, &remote, now + 6), Err(FileError::StaleReference));
    assert!(manager.read_preview(&actor, &file.entry_ref, &file.revision, 4, now + 6).is_err());
    source.qualify_current_read(&object).unwrap();
    assert_eq!(source.read_chunk(&object, 0, 4).unwrap(), b"abcd",
        "explicit family close must preserve a genuinely accepted held source, not just a task row");
    let expire_view = manager.open_file_window(&actor, Some("remote-window"), now + 100).unwrap();
    assert_eq!(manager.expire_file_windows(now + 100 + 30 * 60 * 1_000).unwrap(), 1);
    assert_eq!(manager.validate_browse_view(&actor, &expire_view, now + 101 + 30 * 60 * 1_000), Err(FileError::StaleReference));
    assert_eq!(source.read_chunk(&object, 4, 4).unwrap(), b"efgh", "display expiry cannot cancel accepted channel work");

    let mut view = manager.open_file_window(&owner, Some("owner-window"), now + 200).unwrap();
    let mut saved = Vec::new();
    for index in 0..6 {
        view = manager.home_file_window(&owner, &view, now + 201 + index * 10).unwrap();
        let root = manager.enter_published_entry_in_browse_view(&owner, &selector, &view, now + 202 + index * 10).unwrap();
        let page = manager.list_in_browse_view(&owner, &LocalFileListRequest {
            directory_ref: root.entry_ref, cursor: None, page_size: 128,
        }, &view, now + 203 + index * 10).unwrap();
        let child = page.entries.into_iter().find(|entry| entry.display_name == format!("shortcut-{index}")).unwrap();
        let stale = view.clone();
        let navigated = manager.navigate_browse_directory(&owner, &view, &child.entry_ref, now + 204 + index * 10).unwrap();
        view = navigated.view;
        let request = LocalFileShortcutSaveRequest { operation_id: format!("shortcut.save.{index}"),
            directory_ref: navigated.directory.entry_ref, expected_revision: navigated.directory.revision,
            display_name: format!("Shortcut {index}") };
        let result = manager.save_file_shortcut(&owner, &view, &request, now + 205 + index * 10);
        if index == 5 { assert_eq!(result, Err(FileError::LimitExceeded)); }
        else {
            let (shortcut, reused) = result.unwrap(); assert!(!reused);
            assert_eq!(manager.save_file_shortcut(&owner, &view, &request, now + 206 + index * 10).unwrap(), (shortcut.clone(), true));
            saved.push(shortcut);
        }
        if index == 0 {
            let current_generation = view.page_generation;
            view = manager.home_file_window(&owner, &stale, now + 207).unwrap();
            assert_eq!(view.view_ref, stale.view_ref);
            assert_eq!(view.page_generation, current_generation + 1,
                "Home supersedes an outstanding navigation in the same qualified family");
        }
    }
    let fork = manager.fork_owner_browse_directory(&owner, &view, now + 270).unwrap();
    manager.close_file_window(&owner, "owner-window", now + 271).unwrap();
    assert_eq!(manager.validate_browse_view(&owner, &fork.view, now + 272), Err(FileError::StaleReference));
    let ((shortcuts, heartbeat), observed) = observe_local_file_reads(|| (
        manager.file_shortcuts(&owner).unwrap(), manager.observe_file_display(&owner, now + 273),
    ));
    heartbeat.unwrap(); assert_eq!(shortcuts, saved); assert_metadata_only(&observed);
    assert_eq!(manager.file_shortcuts(&actor).unwrap(), vec![remote_shortcut.clone()]);
    let cold = LocalFileManager::new(fixture.store(), authorization.clone(), fixture.binding()).unwrap();
    assert_eq!(cold.file_shortcuts(&owner).unwrap(), saved, "module-store reload preserves private navigation metadata");
    drop(cold);

    fs::rename(fixture.files.join("shortcut-0"), fixture.files.join("moved-shortcut-0")).unwrap();
    fs::create_dir(fixture.files.join("shortcut-0")).unwrap();
    let owner_view = manager.open_file_window(&owner, Some("owner-window"), now + 280).unwrap();
    assert!(manager.open_file_shortcut(&owner, &owner_view, &saved[0].shortcut_id, now + 281).is_err(),
        "a same-path replacement is not the saved logical entity and has no local fallback");
    manager.validate_browse_view(&owner, &owner_view, now + 282).unwrap();
    let remote_view = manager.open_file_window(&actor, Some("remote-window"), now + 280).unwrap();
    fixture.authorization.set_member_policy(ServerAuthorizationSnapshot {
        schema_version: 1, grants: vec![], file_rules: vec![],
    }, "window.member.revoke");
    assert!(manager.open_file_shortcut(&actor, &remote_view, &remote_shortcut.shortcut_id, now + 281).is_err(),
        "saved navigation metadata does not grant a currently revoked List permission");
    assert!(source.qualify_current_read(&object).is_err(), "view retention never pins stale ACL authority");
    drop(source);
    sharing_views::stop(manager);
}
