use super::*;
use serde_json::json;

struct ReceiptFailure(postgres::Client);
impl ReceiptFailure {
    fn install(fixture: &fixture::Fixture) -> Self {
        let mut sql = fixture.connect_file();
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_directory_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='directory.unknown' AND NEW.state='applied' THEN RAISE EXCEPTION 'owned fixture rejects receipt after real rename'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_directory_receipt BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_directory_receipt();").unwrap();
        Self(sql)
    }
}
impl Drop for ReceiptFailure {
    fn drop(&mut self) {
        let result = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_directory_receipt ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.reject_directory_receipt();");
        if let Err(error) = result { eprintln!("owned directory receipt fixture cleanup failed: {error}"); }
    }
}

fn children(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, now: u64)
    -> Vec<LocalFileEntryView> {
    manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(),
        cursor: None, page_size: 64 }, now).unwrap().entries
}
fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView,
    name: &str, now: u64) -> LocalFileEntryView {
    children(manager, actor, parent, now).into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn rename(operation: &str, source: &LocalFileEntryView, parent: &LocalFileEntryView, name: &str)
    -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::MoveRename {
        source_ref: source.entry_ref.clone(), expected_revision: source.revision.clone(),
        parent_ref: parent.entry_ref.clone(), name: name.into() } }
}
fn idle(manager: &LocalFileManager) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state = manager.native_worker_snapshot().unwrap();
        if state.active_reads == 0 && !state.active_write && state.retained_objects == 0 { return; }
        assert!(Instant::now() < deadline, "actual browse caps did not release: {state:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn locations(fixture: &fixture::Fixture) -> Vec<serde_json::Value> {
    fixture.connect_file().query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a ORDER BY anchor_id", &[])
        .unwrap().into_iter().map(|row| row.get(0)).collect()
}
fn budget_locations(fixture: &fixture::Fixture, template: &serde_json::Value) {
    let parent = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("budget")).unwrap();
    let snapshot = parent.snapshot().unwrap();
    let component = |name: &str, snapshot: yichen_file_native::ObjectSnapshot| json!({
        "name": name.encode_utf16().collect::<Vec<_>>(), "identity": StoredIdentity::from(snapshot.identity),
        "creation_time":snapshot.creation_time });
    let mut rows = Vec::new();
    for index in 0..256 {
        let name = format!("child-{index:04}");
        let child = parent.open_directory(std::ffi::OsStr::new(&name)).unwrap().snapshot().unwrap();
        let identity = StoredIdentity::from(child.identity);
        let mut row = template.clone();
        row["anchor_id"] = json!(sha(format!("budget-{index}").as_bytes()));
        row["physical_key"] = json!(sha(&serde_json::to_vec(&(identity, child.creation_time)).unwrap()));
        row["binding_json"] = json!({"version":1,"identity":identity,"creation_time":child.creation_time});
        row["location_json"]["entry"]["path"] = json!([component("budget", snapshot), component(&name, child)]);
        row["location_json"]["entry"]["snapshot"] = json!(StoredSnapshot::from(child));
        row["location_json"]["entry"]["directory_bindings"] = json!({});
        row["location_json"]["entry"]["root_publication"] = serde_json::Value::Null;
        row["location_json"]["display_name"] = json!("Internal budget fixture");
        row["published"] = json!(false); row["publication_epoch"] = json!(0);
        rows.push(row);
    }
    // One owned metadata transaction seeds valid, unpublished anchors from
    // actual strict snapshots. It is not 256 publication/API effects.
    assert_eq!(fixture.connect_file().execute("INSERT INTO yichen_local_files.entity_anchors SELECT (jsonb_populate_record(NULL::yichen_local_files.entity_anchors,value)).* FROM jsonb_array_elements($1) rows(value)", &[&json!(rows)]).unwrap(), 256);
}
fn phase(start: Instant, label: &str, bound: u64) -> u128 {
    let elapsed = start.elapsed(); println!("directory rename phase {label}: {:.3}s", elapsed.as_secs_f64());
    assert!(elapsed < Duration::from_secs(bound), "phase {label} exceeded its diagnostic bound; investigate, do not raise it");
    elapsed.as_millis()
}

#[test]
#[ignore = "one owned PG/normal protocol6 worker; same-parent owner rename only, no fault kill/SMB"]
fn owner_directory_same_parent_rename_preserves_anchors_and_original_unknown() {
    println!("directory rename bounds: bootstrap normal 2-15s/30s; effects normal <10s/30s; restart <5s/10s; child stop 5s + host tail 3s");
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal6 fixed runtime"));
    assert!(executable.is_absolute() && executable.is_file());
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION);
    assert_eq!(manifest["build"]["worker_proof"], false);
    assert_eq!(manifest["build"]["read_diagnostics"], false);
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared owned runtime"));
    assert!(runtime.is_absolute() && runtime.join("bin/initdb.exe").is_file() && runtime.join("bin/postgres.exe").is_file());
    let start = Instant::now();
    let fixture = fixture::Fixture::for_directory_rename();
    for directory in ["tree", "tree/nested", "tree/nested/denied", "uncertain", "uncertain/nested", "destination", "private-ancestor", "budget"] {
        fs::create_dir(fixture.files.join(directory)).unwrap();
    }
    for index in 0..256 { fs::create_dir(fixture.files.join(format!("budget/child-{index:04}"))).unwrap(); }
    fs::write(fixture.files.join("tree/nested/allowed.bin"), b"abcdefgh").unwrap();
    fs::write(fixture.files.join("tree/nested/denied/secret.bin"), b"deny").unwrap();
    fs::write(fixture.files.join("uncertain/nested/marker.bin"), b"unknown-original").unwrap();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let authorization = Arc::new(PublicationAuthorization { current: fixture.authorization.clone(),
        reject_projection: AtomicBool::new(false), lose_reply: AtomicBool::new(false), catalog_available: AtomicBool::new(true),
        blocked_projection_operation: Mutex::new(None), ack_gate: Mutex::new(None) });
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(),
        fixture.binding(), FileWorkerConfig::production(executable.clone())).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let selected_source = manager.prepare_selected_file_source(&owner, "private-source", &fixture.files.join("body.bin"),
        FileTransferLimits::default(), 899).unwrap();
    let selected = selected_source.describe().unwrap();
    let source = DownloadPreparationSource { source_id: fixture.authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone() },
        entry_ref: selected.object.object_id, expected_revision: selected.object.version, total_bytes: selected.total_bytes };
    let selected_receiver = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files.join("private-ancestor"),
        "later.bin", "private-receiver", &source, FileTransferLimits::default(), 900).unwrap();
    drop(selected_receiver); drop(selected_source); idle(&manager);
    let root = manager.configure_root(&owner, "root.bind", "root", &fixture.connected(), false, None, false).unwrap();
    manager.configure_private_control(&owner, "root.private", "root").unwrap();
    assert_eq!(manager.publish_root(&owner, &LocalFilePublishRootRequest { operation_id: "root.publish".into(),
        root_id: "root".into(), expected_generation: root.security_generation, shared_display_name: "Synthetic root".into() }).unwrap().catalog_state,
        LocalFileDirectoryCatalogState::Confirmed);
    fixture.authorization.permit_root(&root);
    let owner_root = manager.enter_root(&owner, "root", 1000).unwrap();
    let tree = child(&manager, &owner, &owner_root, "tree", 1001);
    let nested = child(&manager, &owner, &tree, "nested", 1002);
    let denied = child(&manager, &owner, &nested, "denied", 1003);
    let uncertain = child(&manager, &owner, &owner_root, "uncertain", 1004);
    let uncertain_nested = child(&manager, &owner, &uncertain, "nested", 1005);
    for (operation, entry) in [("tree.publish", &tree), ("nested.publish", &nested),
        ("denied.publish", &denied), ("uncertain.publish", &uncertain), ("uncertain.nested.publish", &uncertain_nested)] {
        assert_eq!(manager.publish_directory(&owner, &request(operation, entry), 1010).unwrap().catalog_state,
            LocalFileDirectoryCatalogState::Confirmed);
    }
    let targets = manager.published_directory_targets(&owner, &LocalFileDirectoryTargetsRequest { after: None, page_size: 64 }).unwrap();
    let nested_target = manager.lookup_directory_publication(&owner, "nested.publish").unwrap().unwrap().target.unwrap();
    assert!(targets.targets.contains(&nested_target));
    let denied_target = targets.targets.iter().find(|target| target.display_name == "Published denied").unwrap().clone();
    let mut policy = fixture.authorization.grant.lock().unwrap().clone();
    policy.file_rules.push(rule("deny-exact", &denied_target, vec![], vec![ServerFileAction::List, ServerFileAction::ReadPreview,
        ServerFileAction::Download, ServerFileAction::CreateFile, ServerFileAction::ModifyExisting, ServerFileAction::Mkdir,
        ServerFileAction::MoveRename, ServerFileAction::Delete]));
    fixture.authorization.set_member_policy(policy.clone(), "deny.child");
    budget_locations(&fixture, &locations(&fixture)[0]);
    let policy_before = fixture.authorization.store.load_member_authorization(
        &ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()), &fixture.authorization.member, 100).unwrap();
    let remote_root = manager.enter_root(&actor, "root", 1020).unwrap();
    let remote_tree = child(&manager, &actor, &remote_root, "tree", 1021);
    let remote_nested = child(&manager, &actor, &remote_tree, "nested", 1022);
    assert!(!children(&manager, &actor, &remote_nested, 1023).iter().any(|entry| entry.display_name == "denied"));
    assert_eq!(manager.mutate(&actor, &rename("remote.directory", &remote_tree, &remote_root, "forbidden"), 1024), Err(FileError::Unavailable));
    let destination = child(&manager, &owner, &owner_root, "destination", 1025);
    assert_eq!(manager.mutate(&owner, &rename("cross.parent", &tree, &destination, "tree"), 1026), Err(FileError::Unavailable));
    let private = child(&manager, &owner, &owner_root, "private-ancestor", 1027);
    assert_eq!(manager.mutate(&owner, &rename("private.ancestor", &private, &owner_root, "private-moved"), 1028), Err(FileError::Conflict));
    assert!(fixture.files.join("private-ancestor").is_dir() && !fixture.files.join("private-moved").exists());
    let budget = child(&manager, &owner, &owner_root, "budget", 1029);
    assert_eq!(manager.mutate(&owner, &rename("budget.refused", &budget, &owner_root, "budget-moved"), 1029), Err(FileError::LimitExceeded));
    assert!(fixture.files.join("budget").is_dir() && !fixture.files.join("budget-moved").exists());
    assert_eq!(fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.directory_effects WHERE operation_id IN ('budget.refused','private.ancestor')", &[]).unwrap().get::<_, i64>(0), 0);
    assert!(locations(&fixture).iter().all(|row| row["state"] == "active"));
    idle(&manager);
    let bootstrap_ms = phase(start, "bootstrap/publication", 30);

    let effect_start = Instant::now();
    let native_parent = yichen_file_native::NativeDirectory::open_trusted(&fixture.files).unwrap();
    let mut wrong_birth = native_parent.open_directory(std::ffi::OsStr::new("tree")).unwrap().snapshot().unwrap();
    wrong_birth.creation_time += 1;
    assert_eq!(native_parent.rename_child_directory(std::ffi::OsStr::new("tree"), wrong_birth, "wrong-entity"),
        Err(yichen_file_native::NativeError::VersionConflict));
    assert!(!fixture.files.join("wrong-entity").exists()); drop(native_parent);
    let held_tree = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("tree")).unwrap();
    let native_before = held_tree.snapshot().unwrap();
    let held_nested = held_tree.open_directory(std::ffi::OsStr::new("nested")).unwrap();
    let held_child = held_nested.open_file(std::ffi::OsStr::new("allowed.bin"), false).unwrap();
    drop(held_tree); drop(held_nested);
    let refused = rename("held.conflict", &tree, &owner_root, "renamed");
    assert_eq!(manager.mutate(&owner, &refused, 1030), Err(FileError::Conflict));
    assert_eq!(manager.lookup_effect(&owner, "held.conflict").unwrap().unwrap().state, LocalFileEffectState::Rejected);
    assert!(locations(&fixture).iter().all(|row| row["state"] == "active"));
    assert!(!fixture.files.join("renamed").exists()); drop(held_child);
    assert_eq!(manager.mutate(&owner, &refused, 1031), Err(FileError::Conflict), "original refusal is not silently retried");
    let collision = rename("destination.conflict", &tree, &owner_root, "destination");
    assert_eq!(manager.mutate(&owner, &collision, 1031), Err(FileError::Conflict));
    assert!(fixture.files.join("tree").is_dir() && fixture.files.join("destination").is_dir());
    assert!(locations(&fixture).iter().all(|row| row["state"] == "active"));
    let before_locations = locations(&fixture);
    // Parent browse's strict child metadata handles are short-lived and do not
    // acquire an enduring target cap just to prove the upcoming rename.
    let tree = child(&manager, &owner, &owner_root, "tree", 1032);
    let normal = rename("directory.rename", &tree, &owner_root, "renamed");
    let receipt = manager.mutate(&owner, &normal, 1033).unwrap();
    assert_eq!(receipt.state, LocalFileEffectState::Applied);
    assert_eq!(manager.mutate(&owner, &normal, 1034).unwrap(), receipt);
    let after_native = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("renamed")).unwrap().snapshot().unwrap();
    assert_eq!(native_before.identity, after_native.identity); assert_eq!(native_before.creation_time, after_native.creation_time);
    assert!(!fixture.files.join("tree").exists());
    assert_eq!(fs::read(fixture.files.join("renamed/nested/allowed.bin")).unwrap(), b"abcdefgh");
    assert_eq!(fs::read(fixture.files.join("renamed/nested/denied/secret.bin")).unwrap(), b"deny");
    let after_locations = locations(&fixture);
    assert_eq!(before_locations.len(), after_locations.len());
    for (before, after) in before_locations.iter().zip(&after_locations) {
        assert_eq!(before["anchor_id"], after["anchor_id"]); assert_eq!(before["binding_json"], after["binding_json"]);
        assert_eq!(before["publication_epoch"], after["publication_epoch"]);
        assert_eq!(before["sharing_revision"], after["sharing_revision"]);
        assert_eq!(before["location_json"]["display_name"], after["location_json"]["display_name"]);
        let affected = before["location_json"]["entry"]["path"][0]["identity"] == json!(StoredIdentity::from(native_before.identity));
        if affected {
            assert_eq!(after["location_revision"].as_i64().unwrap(), before["location_revision"].as_i64().unwrap() + 1);
            assert_eq!(after["location_json"]["entry"]["path"][0]["name"], json!("renamed".encode_utf16().collect::<Vec<_>>()));
        } else { assert_eq!(before, after); }
    }
    assert_eq!(manager.list(&actor, &LocalFileListRequest { directory_ref: remote_tree.entry_ref, cursor: None, page_size: 64 }, 1040), Err(FileError::StaleReference));
    let refreshed = manager.enter_published_directory(&actor, &nested_target.directory_anchor, 1041).unwrap();
    assert!(!children(&manager, &actor, &refreshed, 1042).iter().any(|entry| entry.display_name == "denied"));
    let policy_after = fixture.authorization.store.load_member_authorization(
        &ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()), &fixture.authorization.member, 100).unwrap();
    assert_eq!(policy_before, policy_after);
    let current_root = manager.known_root_views(&owner).unwrap(); assert_eq!(current_root[0].root_id, "root");
    let effect_ms = phase(effect_start, "normal/held-refusal", 30);

    let uncertain_start = Instant::now();
    let receipt_failure = ReceiptFailure::install(&fixture);
    idle(&manager);
    let uncertain = child(&manager, &owner, &owner_root, "uncertain", 1050);
    let unknown = rename("directory.unknown", &uncertain, &owner_root, "uncertain-renamed");
    assert_eq!(manager.mutate(&owner, &unknown, 1051), Err(FileError::EffectUncertain));
    assert!(!fixture.files.join("uncertain").exists());
    assert_eq!(fs::read(fixture.files.join("uncertain-renamed/nested/marker.bin")).unwrap(), b"unknown-original");
    let unknown_receipt = manager.lookup_effect(&owner, "directory.unknown").unwrap().unwrap();
    assert_eq!(unknown_receipt.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(locations(&fixture).iter().filter(|row| row["state"] == "moving").count(), 2);
    let unknown_target = manager.lookup_directory_publication(&owner, "uncertain.nested.publish").unwrap().unwrap();
    assert!(unknown_target.target.is_none(), "moving bindings never advertise confirmed access");
    drop(receipt_failure);
    let (first, first_exit_us) = sharing_views::stop(manager);
    let restart_start = Instant::now();
    let restarted = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(),
        fixture.binding(), FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&restarted);
    let restart_ms = phase(restart_start, "new manager/normal child", 10);
    assert_eq!(restarted.lookup_effect(&owner, "directory.unknown").unwrap().unwrap(), unknown_receipt);
    assert_eq!(restarted.mutate(&owner, &unknown, 1060), Err(FileError::EffectUncertain));
    assert!(fixture.files.join("uncertain-renamed").exists());
    let root_ref = restarted.enter_root(&owner, "root", 1061).unwrap();
    let later = restarted.mutate(&owner, &LocalFileMutationRequest { operation_id: "later.valid".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: root_ref.entry_ref.clone(), name: "later.bin".into() } }, 1062).unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    assert!(later.accepted_sequence.unwrap() > unknown_receipt.accepted_sequence.unwrap());
    assert_eq!(fs::metadata(fixture.files.join("later.bin")).unwrap().len(), 0);
    let file_rename = restarted.mutate(&owner, &rename("later.rename", later.entry.as_ref().unwrap(), &root_ref,
        "later-renamed.bin"), 1063).unwrap();
    assert_eq!(file_rename.state, LocalFileEffectState::Applied);
    assert!(file_rename.accepted_sequence.unwrap() > later.accepted_sequence.unwrap());
    assert!(!fixture.files.join("later.bin").exists());
    assert_eq!(fs::metadata(fixture.files.join("later-renamed.bin")).unwrap().len(), 0);
    let unknown_ms = phase(uncertain_start, "receipt-unknown/restart/later-FIFO", 30);
    let (second, second_exit_us) = sharing_views::stop(restarted);
    let results = json!({"protocol":yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION,"production_worker":true,
        "phases_ms":{"bootstrap":bootstrap_ms,"normal_and_conflict":effect_ms,"unknown_and_restart":unknown_ms,"new_manager":restart_ms},
        "same_parent_nonempty":true,"native_identity":StoredIdentity::from(native_before.identity),"birth":native_before.creation_time,
        "content_bytes":12,"registered_locations":after_locations.len(),"bounded_unpublished_descendants":256,
        "admission_budget_zero_effect":true,"private_stage_ancestor_refused":true,"collision_refused":true,
        "wrong_birth_zero_effect":true,"member_snapshot_unchanged":true,
        "old_remote_ref_stale":true,"exact_child_deny_preserved":true,"same_op_no_native_replay":true,
        "unknown":unknown_receipt,"later_sequence":later.accepted_sequence,"later_file_rename_sequence":file_rename.accepted_sequence,
        "later_empty_file_rename":true,"actual_exit_us":[first_exit_us,second_exit_us],
        "host_threads":[{"io":first.snapshot().unwrap().host_io_threads,"supervisor":first.snapshot().unwrap().host_supervisor_threads},
            {"io":second.snapshot().unwrap().host_io_threads,"supervisor":second.snapshot().unwrap().host_supervisor_threads}],
        "remote_directory_mutation":false,"recursive_delete":false,"cross_parent":false,"cross_volume":false,"smb":false});
    fs::write(fixture.root.join("directory-rename-results.json"), serde_json::to_vec_pretty(&results).unwrap()).unwrap();
    println!("directory rename raw retained: {}", fixture.root.join("directory-rename-results.json").display());
}
