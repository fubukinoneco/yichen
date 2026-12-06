#![cfg(all(windows, feature = "read-diagnostics"))]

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
use yichen_server::*;
use yichen_transfer::core::TransferSource;

fn unique() -> String {
    let mut bytes = [0; 16]; getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, name: &str, now: u64) -> LocalFileEntryView {
    manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None, page_size: 64 }, now)
        .unwrap().entries.into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn bind(manager: &LocalFileManager, owner: &TrustedFileActor, entry: &LocalFileEntryView, operation: &str, now: u64) -> LocalFileDirectoryTarget {
    manager.register_directory_binding(owner, &LocalFileDirectoryBindingRequest { operation_id: operation.into(),
        directory_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), display_name: operation.into() }, now)
        .unwrap().target.unwrap()
}
fn rule(id: &str, target: &LocalFileDirectoryTarget, allow: Vec<ServerFileAction>, deny: Vec<ServerFileAction>) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
        definition_version: target.definition_version, directory_anchor: target.directory_anchor.clone(), include_descendants: true, allow, deny }
}
fn request(operation: &str, source: &LocalFileEntryView, parent: &LocalFileEntryView, name: &str) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::MoveRename {
        source_ref: source.entry_ref.clone(), expected_revision: source.revision.clone(), parent_ref: parent.entry_ref.clone(), name: name.into() } }
}
fn children(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, now: u64) -> Vec<LocalFileEntryView> {
    let mut cursor = None;
    let mut entries = Vec::new();
    loop {
        let page = manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor, page_size: 64 }, now).unwrap();
        entries.extend(page.entries);
        cursor = page.next_cursor;
        if cursor.is_none() { return entries; }
    }
}
fn anchors(fixture: &fixture::Fixture) -> Vec<serde_json::Value> {
    fixture.connect_file().query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a ORDER BY anchor_id", &[])
        .unwrap().into_iter().map(|row| row.get(0)).collect()
}
fn idle(manager: &LocalFileManager) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state = manager.native_worker_snapshot().unwrap();
        if state.active_reads == 0 && !state.active_write && state.retained_objects == 0 { return; }
        assert!(Instant::now() < deadline, "owned move handles did not release: {state:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct MoveAuthorization {
    current: Arc<authorization::RealAuthorization>,
    block_ack: AtomicBool,
    ack_calls: AtomicUsize,
}
impl LocalFileAuthorizationPort for MoveAuthorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> { self.current.authorize(actor, target, action) }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor,
        checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_effect(actor, checks, effect)
    }
    fn fenced_directory_move(&self, actor: &TrustedFileActor, source: &FileAuthorizationTarget,
        parent: &FileAuthorizationTarget, stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_directory_move(actor, source, parent, stamp, effect)
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_root_change(actor, published, effect)
    }
    fn fenced_directory_binding_reconciliation(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.ack_calls.fetch_add(1, Ordering::SeqCst);
        if self.block_ack.load(Ordering::SeqCst) { return Err(FileError::Unavailable); }
        self.current.fenced_directory_binding_reconciliation(actor, effect)
    }
    fn fenced_directory_publication_ack(&self, actor: &TrustedFileActor,
        ack: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_directory_publication_ack(actor, ack)
    }
    fn fenced_directory_catalog(&self, actor: &TrustedFileActor,
        read: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_directory_catalog(actor, read)
    }
    fn fenced_download_acceptance(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp, key: Option<&str>, accept: &mut dyn FnMut() -> Result<(), FileError>) -> Result<(), FileError> {
        self.current.fenced_download_acceptance(actor, target, stamp, key, accept)
    }
}
fn stop(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u128) {
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop(); let begun = Instant::now();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); let elapsed = begun.elapsed().as_micros(); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|value| value.host_io_threads != 0 || value.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "owned worker host threads did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifecycle, elapsed)
}
struct ReceiptFailure(postgres::Client);
impl ReceiptFailure {
    fn install(fixture: &fixture::Fixture) -> Self {
        let mut sql = fixture.connect_file();
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_move_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id IN ('move.unknown','move.unknown.same') AND NEW.state='applied' THEN RAISE EXCEPTION 'owned fixture rejects receipt after actual directory move'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_move_receipt BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_move_receipt();").unwrap();
        Self(sql)
    }
}
impl Drop for ReceiptFailure {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_move_receipt ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.reject_move_receipt();") {
            eprintln!("owned move receipt fixture cleanup failed: {error}");
        }
    }
}

#[test]
#[ignore = "T4-owned standalone Ready bootstrap; no native business or PG server start"]
fn prepare_directory_move_owned_ready_fixture() {
    fixture::Fixture::prepare_directory_move();
}

#[test]
#[ignore = "standalone owned A1-only Ready bootstrap; no PG server start or file-worker"]
fn prepare_directory_move_scope_owned_ready_fixture() {
    fixture::Fixture::prepare_directory_move_scope();
}

#[test]
#[ignore = "isolated owned Ready PG; A1-only Move snapshot fence, not a native phase or dual-volume actual"]
fn member_directory_move_snapshot_fence_allows_without_reentry_and_rechecks_revocation() {
    let fixture = fixture::Fixture::for_directory_move_scope();
    let started = Instant::now();
    let authorization = &fixture.authorization;
    let actor = member(authorization);
    authorization.store.reconcile_published_roots(&authorization.owner, vec![
        ServerFileRootDefinition { root_id: "a1-move-source".into(), security_generation: 1,
            definition_version: 1, published: true,
            directory_anchors: ["source".into(), "protected".into()].into() },
        ServerFileRootDefinition { root_id: "a1-move-destination".into(), security_generation: 1,
            definition_version: 1, published: true, directory_anchors: ["parent".into()].into() },
    ], 100).unwrap();
    let original = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        ServerFileAuthorizationRule { rule_id: "move-source".into(), root_id: "a1-move-source".into(),
            root_security_generation: 1, definition_version: 1, directory_anchor: "source".into(),
            include_descendants: true, allow: vec![ServerFileAction::MoveRename], deny: vec![] },
        ServerFileAuthorizationRule { rule_id: "move-parent".into(), root_id: "a1-move-destination".into(),
            root_security_generation: 1, definition_version: 1, directory_anchor: "parent".into(),
            include_descendants: false, allow: vec![ServerFileAction::MoveRename], deny: vec![] },
    ] };
    authorization.set_member_policy(original.clone(), "move-fence-grant");
    let source = FileAuthorizationTarget { root_id: "a1-move-source".into(), root_security_generation: 1,
        definition_version: 1, directory_anchor: "source".into(), ancestor_anchors: [].into() };
    let parent = FileAuthorizationTarget { root_id: "a1-move-destination".into(), root_security_generation: 1,
        definition_version: 1, directory_anchor: "parent".into(), ancestor_anchors: [].into() };
    let protected = FileAuthorizationTarget { directory_anchor: "protected".into(),
        ancestor_anchors: ["source".into()].into(), ..source.clone() };
    let snapshot = authorization.action_snapshot(&actor).unwrap().unwrap();
    let stamp = snapshot.authorize_directory_move_inheritance(&source).unwrap();
    let captures = authorization.captures.load(Ordering::SeqCst);
    let mut other = fixture.connect_a1();
    other.batch_execute("SET lock_timeout='30ms'").unwrap();
    let mut callbacks = 0;
    let make_receipt = || LocalFileEffectReceipt { operation_id: "a1-move-fence-marker".into(),
        state: LocalFileEffectState::Applied, accepted_sequence: Some(1), failure: None,
        entry: None, recycle_id: None };
    let receipt = authorization.fenced_directory_move(&actor, &source, &parent, stamp, &mut |current| {
        assert_eq!(current.authorize_directory_move_inheritance(&source).unwrap(), stamp);
        assert_eq!(current.authorize(&parent, ServerFileAction::MoveRename).unwrap(), stamp);
        assert_eq!(current.authorize(&protected, ServerFileAction::MoveRename).unwrap(), stamp);
        for action in [ServerFileAction::Download, ServerFileAction::Delete, ServerFileAction::CreateFile] {
            assert_eq!(current.authorize(&source, action), Err(FileError::Denied));
        }
        let blocked = other.execute("UPDATE yichen_server.authorization_state SET active=active WHERE workspace_id=$1",
            &[&authorization.workspace]).expect_err("current A1 S lease holds the actual policy state");
        assert_eq!(blocked.code().map(|code| code.code()), Some("55P03"));
        callbacks += 1;
        Ok(make_receipt())
    }).unwrap();
    assert_eq!(receipt, make_receipt());
    assert_eq!(callbacks, 1);
    assert_eq!(authorization.captures.load(Ordering::SeqCst), captures,
        "the allowed callback uses its pure snapshot, not action_snapshot under the same Mutex");

    let mut changed = original.clone();
    changed.file_rules.push(ServerFileAuthorizationRule { rule_id: "protect-child".into(),
        root_id: source.root_id.clone(), root_security_generation: 1, definition_version: 1,
        directory_anchor: "protected".into(), include_descendants: true, allow: vec![],
        deny: vec![ServerFileAction::MoveRename] });
    authorization.set_member_policy(changed, "move-fence-deny-child");
    assert_eq!(authorization.fenced_directory_move(&actor, &source, &parent, stamp, &mut |_| {
        callbacks += 1; Ok(make_receipt())
    }), Err(FileError::Conflict), "an earlier qualification cannot cross the later effect fence");
    let fresh = authorization.action_snapshot(&actor).unwrap().unwrap();
    let fresh_stamp = fresh.authorize_directory_move_inheritance(&source).unwrap();
    assert_eq!(fresh.authorize(&protected, ServerFileAction::MoveRename), Err(FileError::Denied));
    let native_calls = AtomicUsize::new(0);
    assert_eq!(authorization.fenced_directory_move(&actor, &source, &parent, fresh_stamp, &mut |current| {
        current.authorize(&protected, ServerFileAction::MoveRename)?;
        native_calls.fetch_add(1, Ordering::SeqCst);
        Ok(make_receipt())
    }), Err(FileError::Denied));
    assert_eq!(native_calls.load(Ordering::SeqCst), 0,
        "this A1 callback refuses before its synthetic native boundary; not a tree-inventory actual");

    let mut exact_only = original.clone();
    exact_only.file_rules[0].include_descendants = false;
    authorization.set_member_policy(exact_only, "move-fence-exact-source");
    let fresh = authorization.action_snapshot(&actor).unwrap().unwrap();
    let exact_stamp = fresh.authorize(&source, ServerFileAction::MoveRename).unwrap();
    assert_eq!(authorization.fenced_directory_move(&actor, &source, &parent, exact_stamp, &mut |_| {
        callbacks += 1; Ok(make_receipt())
    }), Err(FileError::Denied));
    let mut wrong_actor = actor.clone();
    if let TrustedFileActor::ServerMember { member_id, .. } = &mut wrong_actor { *member_id = unique(); }
    assert_eq!(authorization.fenced_directory_move(&wrong_actor, &source, &parent, exact_stamp, &mut |_| {
        callbacks += 1; Ok(make_receipt())
    }), Err(FileError::Denied));
    assert_eq!(callbacks, 1);
    assert!(started.elapsed() < Duration::from_secs(120), "owned A1-only diagnostic boundary");
}

#[test]
#[ignore = "T4-owned isolated PG/normal protocol7 worker; owner same-root metadata moves, same-operation ACK and unknown"]
fn owner_directory_moves_over_256_registered_locations_invalidate_old_rules_and_keep_original_receipts() {
    let fixture = fixture::Fixture::for_directory_move();
    let registered_count = 300;
    for path in ["source/nested", "source/registered", "destination/deep", "destination/deep/collision", "uncertain/nested", "uncertain/unregistered", "uncertain-same/nested", "private-parent"] {
        fs::create_dir_all(fixture.files.join(path)).unwrap();
    }
    for index in 0..registered_count { fs::create_dir(fixture.files.join(format!("source/registered/item-{index:04}"))).unwrap(); }
    fs::write(fixture.files.join("source/nested/body.bin"), b"abcdefgh").unwrap();
    fs::write(fixture.files.join("uncertain/nested/body.bin"), b"unknown-original").unwrap();
    fs::write(fixture.files.join("uncertain/unregistered/body.bin"), b"unknown-unregistered").unwrap();
    fs::write(fixture.files.join("uncertain-same/nested/body.bin"), b"unknown-same-parent").unwrap();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("fixed normal protocol7 worker"));
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION);
    assert_eq!(manifest["build"]["worker_proof"], false);
    assert_eq!(manifest["build"]["read_diagnostics"], false);
    let authorization = Arc::new(MoveAuthorization { current: fixture.authorization.clone(),
        block_ack: AtomicBool::new(false), ack_calls: AtomicUsize::new(0) });
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(),
        fixture.binding(), FileWorkerConfig::production(executable.clone())).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let selected_source = manager.prepare_selected_file_source(&owner, "move.private.source", &fixture.files.join("body.bin"),
        FileTransferLimits::default(), 899).unwrap();
    let selected = selected_source.describe().unwrap();
    let source_binding = DownloadPreparationSource { source_id: fixture.authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone() },
        entry_ref: selected.object.object_id, expected_revision: selected.object.version, total_bytes: selected.total_bytes };
    let selected_receiver = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files.join("private-parent"),
        "later.bin", "move.private.receiver", &source_binding, FileTransferLimits::default(), 900).unwrap();
    drop(selected_receiver); drop(selected_source); idle(&manager);
    let (_, owner_root) = fixture.enter_legal_files(&manager, &owner, Some("move.private"), 990);
    let source = child(&manager, &owner, &owner_root, "source", 1001);
    let nested = child(&manager, &owner, &source, "nested", 1002);
    let destination = child(&manager, &owner, &owner_root, "destination", 1003);
    let deep = child(&manager, &owner, &destination, "deep", 1004);
    let source_target = bind(&manager, &owner, &source, "move.bind.source", 1005);
    let nested_target = bind(&manager, &owner, &nested, "move.bind.nested", 1006);
    let destination_target = bind(&manager, &owner, &destination, "move.bind.destination", 1007);
    let registered = child(&manager, &owner, &source, "registered", 1008);
    bind(&manager, &owner, &registered, "move.bind.registered", 1009);
    let registered_children = children(&manager, &owner, &registered, 1009);
    assert_eq!(registered_children.len(), registered_count);
    let registration_started = Instant::now();
    for (index, entry) in registered_children.iter().enumerate() {
        bind(&manager, &owner, entry, &format!("move.bind.item.{index}"), 1009);
    }
    let registration_us = registration_started.elapsed().as_micros();
    let actions = vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download];
    let policy = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        rule("old-source", &source_target, actions.clone(), vec![]),
        rule("old-special-deny", &nested_target, vec![], vec![ServerFileAction::Download]),
        rule("target-parent", &destination_target, actions.clone(), vec![]) ] };
    fixture.authorization.set_member_policy(policy.clone(), "move.policy");
    let remote_source = manager.enter_published_directory(&actor, &source_target.directory_anchor, 1010).unwrap();
    let remote_nested = child(&manager, &actor, &remote_source, "nested", 1011);
    let before = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap();
    let private_parent = child(&manager, &owner, &owner_root, "private-parent", 1011);
    assert_eq!(manager.mutate(&owner, &request("move.private.ancestor", &private_parent, &deep, "private-moved"), 1012), Err(FileError::Conflict));
    assert!(fixture.files.join("private-parent").is_dir() && !fixture.files.join("destination/deep/private-moved").exists());
    assert_eq!(manager.mutate(&owner, &request("move.self", &source, &nested, "invalid"), 1012), Err(FileError::Conflict));
    let before_refusal = anchors(&fixture);
    assert_eq!(manager.mutate(&owner, &request("move.collision", &source, &deep, "collision"), 1013), Err(FileError::Conflict));
    assert_eq!(manager.lookup_effect(&owner, "move.collision").unwrap().unwrap().state, LocalFileEffectState::Rejected);
    assert_eq!(anchors(&fixture), before_refusal, "known refusal restores every original registered row exactly");
    assert!(fixture.files.join("source/nested/body.bin").is_file());
    let native_before = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("source")).unwrap().snapshot().unwrap();
    let normal = request("move.normal", &source, &deep, "moved");
    authorization.block_ack.store(true, Ordering::SeqCst);
    let move_started = Instant::now();
    let (receipt, observed) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&owner, &normal, 1014));
    let cross_parent_us = move_started.elapsed().as_micros();
    let receipt = receipt.unwrap(); assert_eq!(receipt.state, LocalFileEffectState::Applied);
    assert_eq!(observed.commands.list_requests, 0, "move does not build a recursive content manifest");
    assert_eq!(observed.commands.range_reads, 0, "owner directory move does not read content");
    assert!(!fixture.files.join("source").exists());
    assert_eq!(fs::read(fixture.files.join("destination/deep/moved/nested/body.bin")).unwrap(), b"abcdefgh");
    let native_after = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("destination/deep/moved")).unwrap().snapshot().unwrap();
    assert_eq!(native_before.identity, native_after.identity); assert_eq!(native_before.creation_time, native_after.creation_time);
    assert_eq!(manager.mutate(&owner, &normal, 1015).unwrap(), receipt);
    let pending: String = fixture.connect_file().query_one("SELECT phase FROM yichen_local_files.directory_effects WHERE operation_id='move.normal'", &[]).unwrap().get(0);
    assert_eq!(pending, "partial", "catalog failure does not turn a known Applied move into replayable uncertainty");
    let move_row = fixture.connect_file().query_one("SELECT octet_length(manifest_json::text),manifest_json->>'item_count' FROM yichen_local_files.directory_effects WHERE operation_id='move.normal'", &[]).unwrap();
    assert_eq!(move_row.get::<_, String>(1).parse::<usize>().unwrap(), registered_count + 3);
    let manifest_bytes: i32 = move_row.get(0);
    assert!(manifest_bytes < 16 * 1024, "main manifest is independent of registered descendant count");
    let saved = fixture.connect_file().query_one("SELECT count(*),bool_and(accepted_sequence=$1 AND evidence_json->>'metadata_only'='true') FROM yichen_local_files.directory_effect_items WHERE operation_id='move.normal'", &[&(receipt.accepted_sequence.unwrap() as i64)]).unwrap();
    assert_eq!(saved.get::<_, i64>(0), (registered_count + 3) as i64);
    assert_eq!(saved.get::<_, Option<bool>>(1), Some(true), "metadata items retain the original admitted operation, never a new dispatch queue");
    let changed = anchors(&fixture);
    let affected: Vec<_> = changed.iter().filter(|row| row["permission_retired_at"] != serde_json::Value::Null).collect();
    assert_eq!(affected.len(), registered_count + 3, "source itself and every registered descendant retire their old special binding");
    assert!(affected.iter().all(|row| row["state"] == "active"));
    for original in ["move.bind.source", "move.bind.nested"] {
        let binding = manager.lookup_directory_binding(&owner, original).unwrap().unwrap();
        assert_eq!(binding.catalog_state, LocalFileDirectoryCatalogState::Retired); assert!(binding.target.is_none());
    }
    assert!(matches!(manager.list(&actor, &LocalFileListRequest { directory_ref: remote_nested.entry_ref,
        cursor: None, page_size: 64 }, 1016), Err(FileError::StaleReference)));
    assert!(manager.enter_published_directory(&actor, &source_target.directory_anchor, 1016).is_err(),
        "old source grant remains fail-closed even before A1 receives the catalog retirement");
    let (original_lookup, no_ack_dispatch) = yichen_file_worker::observe_worker_reads(|| manager.lookup_effect(&owner, "move.normal"));
    assert_eq!(original_lookup.unwrap().unwrap(), receipt);
    assert_eq!(no_ack_dispatch.ipc_requests, 0);
    authorization.block_ack.store(false, Ordering::SeqCst);
    let (original_lookup, ack_dispatch) = yichen_file_worker::observe_worker_reads(|| manager.lookup_effect(&owner, "move.normal"));
    assert_eq!(original_lookup.unwrap().unwrap(), receipt); assert_eq!(ack_dispatch.ipc_requests, 0);
    assert_eq!(fixture.connect_file().query_one("SELECT phase FROM yichen_local_files.directory_effects WHERE operation_id='move.normal'", &[]).unwrap().get::<_, String>(0), "applied");
    let after = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap();
    assert_eq!(before, after, "moving directories invalidates bindings, never recopies a member snapshot");
    let remote_destination = manager.enter_published_directory(&actor, &destination_target.directory_anchor, 1017).unwrap();
    let remote_deep = child(&manager, &actor, &remote_destination, "deep", 1018);
    let remote_moved = child(&manager, &actor, &remote_deep, "moved", 1019);
    let remote_nested = child(&manager, &actor, &remote_moved, "nested", 1020);
    let remote_body = child(&manager, &actor, &remote_nested, "body.bin", 1021);
    let mut body = manager.transfer_source(&actor, &remote_body.entry_ref, &remote_body.revision, FileTransferLimits::default(), 1022).unwrap();
    let object = body.describe().unwrap().object; assert_eq!(body.read_chunk(&object, 0, 8).unwrap(), b"abcdefgh");
    drop(body);
    let mut deny = policy.clone(); deny.file_rules.push(rule("target-ancestor-deny", &destination_target, vec![], vec![ServerFileAction::Download]));
    fixture.authorization.set_member_policy(deny, "move.target.deny");
    assert!(matches!(manager.transfer_source(&actor, &remote_body.entry_ref, &remote_body.revision, FileTransferLimits::default(), 1023), Err(FileError::Denied)));

    let owner_moved = child(&manager, &owner, &deep, "moved", 1024);
    let owner_nested = child(&manager, &owner, &owner_moved, "nested", 1025);
    let owner_registered = child(&manager, &owner, &owner_moved, "registered", 1025);
    let lazy_child = children(&manager, &owner, &owner_registered, 1025).into_iter().next().unwrap();
    let new_source_target = bind(&manager, &owner, &owner_moved, "move.bind.current.source", 1025);
    let new_nested_target = bind(&manager, &owner, &owner_nested, "move.bind.current.nested", 1025);
    let lazy_target = bind(&manager, &owner, &lazy_child, "move.bind.lazy", 1025);
    assert_ne!(new_source_target.directory_anchor, source_target.directory_anchor);
    assert_ne!(new_nested_target.directory_anchor, nested_target.directory_anchor);
    let same_parent_policy = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        rule("target-parent", &destination_target, actions.clone(), vec![]),
        rule("current-source-deny", &new_source_target, vec![], vec![ServerFileAction::Download]),
        rule("current-nested-allow", &new_nested_target, actions.clone(), vec![]),
        rule("current-lazy-allow", &lazy_target, actions.clone(), vec![]) ] };
    fixture.authorization.set_member_policy(same_parent_policy.clone(), "move.same.policy");
    let fresh_destination = manager.enter_published_directory(&actor, &destination_target.directory_anchor, 1026).unwrap();
    let fresh_deep = child(&manager, &actor, &fresh_destination, "deep", 1026);
    let fresh_moved = child(&manager, &actor, &fresh_deep, "moved", 1026);
    let fresh_nested = child(&manager, &actor, &fresh_moved, "nested", 1026);
    let fresh_body = child(&manager, &actor, &fresh_nested, "body.bin", 1026);
    assert!(matches!(manager.transfer_source(&actor, &fresh_body.entry_ref, &fresh_body.revision,
        FileTransferLimits::default(), 1026), Err(FileError::Denied)), "a live source ancestor deny overrides a child allow");
    idle(&manager);
    let same_parent = request("move.same", &owner_moved, &deep, "renamed");
    let same_started = Instant::now();
    let (same_receipt, same_observed) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&owner, &same_parent, 1027));
    let same_parent_us = same_started.elapsed().as_micros();
    let same_receipt = same_receipt.unwrap(); assert_eq!(same_receipt.state, LocalFileEffectState::Applied);
    assert_eq!(same_observed.commands.list_requests, 0); assert_eq!(same_observed.commands.range_reads, 0);
    assert_eq!(fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.directory_effect_items WHERE operation_id='move.same'", &[]).unwrap().get::<_, i64>(0), (registered_count + 3) as i64,
        "entity ancestry finds retired lazy metadata even when its raw path still predates the first move");
    assert!(!fixture.files.join("destination/deep/moved").exists());
    assert_eq!(fs::read(fixture.files.join("destination/deep/renamed/nested/body.bin")).unwrap(), b"abcdefgh");
    let native_same = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("destination/deep/renamed")).unwrap().snapshot().unwrap();
    assert_eq!(native_same.identity, native_before.identity); assert_eq!(native_same.creation_time, native_before.creation_time);
    for operation in ["move.bind.current.source", "move.bind.current.nested", "move.bind.lazy"] {
        let retired = manager.lookup_directory_binding(&owner, operation).unwrap().unwrap();
        assert_eq!(retired.catalog_state, LocalFileDirectoryCatalogState::Retired); assert!(retired.target.is_none());
    }
    let same_policy_after = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap();
    assert_eq!(same_policy_after.snapshot, same_parent_policy);
    let refreshed_destination = manager.enter_published_directory(&actor, &destination_target.directory_anchor, 1028).unwrap();
    let refreshed_deep = child(&manager, &actor, &refreshed_destination, "deep", 1028);
    let renamed = child(&manager, &actor, &refreshed_deep, "renamed", 1028);
    let renamed_nested = child(&manager, &actor, &renamed, "nested", 1028);
    let renamed_body = child(&manager, &actor, &renamed_nested, "body.bin", 1028);
    let mut inherited = manager.transfer_source(&actor, &renamed_body.entry_ref, &renamed_body.revision, FileTransferLimits::default(), 1028).unwrap();
    let object = inherited.describe().unwrap().object; assert_eq!(inherited.read_chunk(&object, 0, 8).unwrap(), b"abcdefgh");
    drop(inherited);

    let uncertain = child(&manager, &owner, &owner_root, "uncertain", 1030);
    let uncertain_nested = child(&manager, &owner, &uncertain, "nested", 1031);
    bind(&manager, &owner, &uncertain, "move.bind.uncertain", 1032);
    bind(&manager, &owner, &uncertain_nested, "move.bind.uncertain.nested", 1033);
    let uncertain_same = child(&manager, &owner, &owner_root, "uncertain-same", 1033);
    let uncertain_same_nested = child(&manager, &owner, &uncertain_same, "nested", 1033);
    bind(&manager, &owner, &uncertain_same, "move.bind.uncertain.same", 1033);
    bind(&manager, &owner, &uncertain_same_nested, "move.bind.uncertain.same.nested", 1033);
    let unknown = request("move.unknown", &uncertain, &deep, "unknown-moved");
    let unknown_same = request("move.unknown.same", &uncertain_same, &owner_root, "unknown-same");
    let failure = ReceiptFailure::install(&fixture);
    assert_eq!(manager.mutate(&owner, &unknown, 1034), Err(FileError::EffectUncertain));
    assert!(!fixture.files.join("uncertain").exists());
    assert_eq!(fs::read(fixture.files.join("destination/deep/unknown-moved/nested/body.bin")).unwrap(), b"unknown-original");
    let unknown_receipt = manager.lookup_effect(&owner, "move.unknown").unwrap().unwrap();
    assert_eq!(unknown_receipt.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(manager.mutate(&owner, &unknown_same, 1035), Err(FileError::EffectUncertain));
    let unknown_same_receipt = manager.lookup_effect(&owner, "move.unknown.same").unwrap().unwrap();
    assert_eq!(unknown_same_receipt.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(fs::read(fixture.files.join("unknown-same/nested/body.bin")).unwrap(), b"unknown-same-parent");
    assert_eq!(fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.entity_anchors WHERE state='moving'", &[]).unwrap().get::<_, i64>(0), 4);
    drop(failure);
    let (first, first_exit_us) = stop(manager);
    // Simulate external Windows renames only inside this run's owned fixture.
    fs::rename(fixture.files.join("destination/deep/unknown-moved"), fixture.files.join("external-source")).unwrap();
    fs::rename(fixture.files.join("external-source/nested"), fixture.files.join("external-registered")).unwrap();
    fs::rename(fixture.files.join("unknown-same"), fixture.files.join("external-same")).unwrap();
    fs::create_dir(fixture.files.join("uncertain")).unwrap();
    fs::create_dir(fixture.files.join("destination/deep/unknown-moved")).unwrap();
    let restarted = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&restarted);
    assert_eq!(restarted.lookup_effect(&owner, "move.unknown").unwrap().unwrap(), unknown_receipt);
    let (replayed, no_dispatch) = yichen_file_worker::observe_worker_reads(|| restarted.mutate(&owner, &unknown, 1040));
    assert_eq!(replayed, Err(FileError::EffectUncertain)); assert_eq!(no_dispatch.ipc_requests, 0);
    let (replayed_same, no_same_dispatch) = yichen_file_worker::observe_worker_reads(|| restarted.mutate(&owner, &unknown_same, 1040));
    assert_eq!(replayed_same, Err(FileError::EffectUncertain)); assert_eq!(no_same_dispatch.ipc_requests, 0);
    assert_eq!(restarted.lookup_effect(&owner, "move.unknown.same").unwrap().unwrap(), unknown_same_receipt);
    let (_, root_ref) = fixture.enter_legal_files(&restarted, &owner, None, 1041);
    let visible = children(&restarted, &owner, &root_ref, 1041);
    for name in ["external-source", "external-registered", "external-same", "uncertain"] {
        assert!(!visible.iter().any(|entry| entry.display_name == name), "original entity/ancestry/slot stays excluded after external rename: {name}");
    }
    let restarted_destination = child(&restarted, &owner, &root_ref, "destination", 1041);
    let restarted_deep = child(&restarted, &owner, &restarted_destination, "deep", 1041);
    assert!(!children(&restarted, &owner, &restarted_deep, 1041).iter().any(|entry| entry.display_name == "unknown-moved"));
    assert_eq!(restarted.mutate(&owner, &LocalFileMutationRequest { operation_id: "move.unknown.slot".into(),
        mutation: LocalFileMutation::Mkdir { parent_ref: root_ref.entry_ref.clone(), name: "UnCertain".into() } }, 1041), Err(FileError::Denied));
    assert_eq!(restarted.mutate(&owner, &LocalFileMutationRequest { operation_id: "move.unknown.destination".into(),
        mutation: LocalFileMutation::Mkdir { parent_ref: restarted_deep.entry_ref.clone(), name: "unknown-moved".into() } }, 1041), Err(FileError::Denied));
    assert_eq!(fs::read(fixture.files.join("external-registered/body.bin")).unwrap(), b"unknown-original");
    assert_eq!(fs::read(fixture.files.join("external-source/unregistered/body.bin")).unwrap(), b"unknown-unregistered");
    let later = restarted.mutate(&owner, &LocalFileMutationRequest { operation_id: "move.later".into(), mutation: LocalFileMutation::CreateFile {
        parent_ref: root_ref.entry_ref, name: "later.bin".into() } }, 1042).unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    assert!(later.accepted_sequence.unwrap() > unknown_receipt.accepted_sequence.unwrap());
    assert!(later.accepted_sequence.unwrap() > unknown_same_receipt.accepted_sequence.unwrap());
    assert_eq!(fs::metadata(fixture.files.join("later.bin")).unwrap().len(), 0);
    let (second, second_exit_us) = stop(restarted);
    fs::write(fixture.root.join("directory-move-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "normal":receipt,"same_parent":same_receipt,"unknown":unknown_receipt,"unknown_same_parent":unknown_same_receipt,
        "later":later,"cross_parent_commands":observed.commands,"same_parent_commands":same_observed.commands,
        "registered_locations":registered_count + 3,"manifest_bytes":manifest_bytes,
        "registration_us":registration_us,"cross_parent_with_metadata_transactions_us":cross_parent_us,
        "same_parent_with_metadata_transactions_us":same_parent_us,"catalog_ack_calls":authorization.ack_calls.load(Ordering::SeqCst),
        "failed_ack_lookup_ipc":no_ack_dispatch.ipc_requests,"successful_ack_lookup_ipc":ack_dispatch.ipc_requests,
        "restart_original_ipc":no_dispatch.ipc_requests,"restart_same_parent_original_ipc":no_same_dispatch.ipc_requests,
        "first_exit_us":first_exit_us,"second_exit_us":second_exit_us,
        "first_actual_exit":first.actual_exit(),"second_actual_exit":second.actual_exit(),
        "first_host_threads":first.snapshot().map(|snapshot|(snapshot.host_io_threads,snapshot.host_supervisor_threads)),
        "second_host_threads":second.snapshot().map(|snapshot|(snapshot.host_io_threads,snapshot.host_supervisor_threads))
    })).unwrap()).unwrap();
}
