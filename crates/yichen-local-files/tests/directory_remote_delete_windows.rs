#![cfg(all(windows, feature = "read-diagnostics"))]

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

use self::owner as local_actor;
use sha2::{Digest, Sha256};
use std::{fs, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf,
    sync::{Arc, Mutex, mpsc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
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
fn owner(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn children(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, now: u64) -> Vec<LocalFileEntryView> {
    let mut entries = Vec::new(); let mut cursor = None;
    loop {
        let page = manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor, page_size: 64 }, now).unwrap();
        entries.extend(page.entries); cursor = page.next_cursor;
        if cursor.is_none() { return entries; }
    }
}
fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, name: &str, now: u64) -> LocalFileEntryView {
    children(manager, actor, parent, now).into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn bind(manager: &LocalFileManager, actor: &TrustedFileActor, entry: &LocalFileEntryView, operation: &str, now: u64) -> LocalFileDirectoryTarget {
    manager.register_directory_binding(actor, &LocalFileDirectoryBindingRequest { operation_id: operation.into(),
        directory_ref: entry.entry_ref.clone(), expected_revision: entry.revision.clone(), display_name: operation.into() }, now)
        .unwrap().target.unwrap()
}
fn rule(id: &str, target: &LocalFileDirectoryTarget, allow: Vec<ServerFileAction>, deny: Vec<ServerFileAction>) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
        definition_version: target.definition_version, directory_anchor: target.directory_anchor.clone(), include_descendants: true, allow, deny }
}
fn policy(rules: Vec<ServerFileAuthorizationRule>) -> ServerAuthorizationSnapshot {
    ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: rules }
}
fn delete(operation: &str, source: &LocalFileEntryView) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::Delete {
        entry_ref: source.entry_ref.clone(), expected_revision: source.revision.clone() } }
}
fn idle(manager: &LocalFileManager) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state = manager.native_worker_snapshot().unwrap();
        if state.active_reads == 0 && !state.active_write && state.retained_objects == 0 { return; }
        assert!(Instant::now() < deadline, "owned remote-delete handles did not release: {state:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn stop(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u128) {
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop(); let begun = Instant::now();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); let elapsed = begun.elapsed().as_micros(); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|value| value.host_io_threads != 0 || value.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "owned remote-delete worker host tail did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifecycle, elapsed)
}

struct Pause { entered: mpsc::Sender<()>, proceed: mpsc::Receiver<()> }
struct ScopedAuthorization {
    current: Arc<authorization::RealAuthorization>,
    block_ack: AtomicBool,
    pause: Mutex<Option<Pause>>,
}
impl LocalFileAuthorizationPort for ScopedAuthorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> { self.current.authorize(actor, target, action) }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor, checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_effect(actor, checks, effect)
    }
    fn fenced_directory_delete(&self, actor: &TrustedFileActor, source: &FileAuthorizationTarget, stamp: FileAuthorizationStamp,
        effect: &mut dyn FnMut(&dyn LocalFileActionSnapshot) -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_directory_delete(actor, source, stamp, &mut |snapshot| {
            if let Some(pause) = self.pause.lock().map_err(|_| FileError::Unavailable)?.take() {
                pause.entered.send(()).map_err(|_| FileError::Unavailable)?;
                pause.proceed.recv_timeout(Duration::from_secs(10)).map_err(|_| FileError::Unavailable)?;
            }
            effect(snapshot)
        })
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, published: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_root_change(actor, published, effect)
    }
    fn fenced_directory_binding_reconciliation(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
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
}
struct ReceiptFailure(postgres::Client);
impl ReceiptFailure {
    fn install(fixture: &fixture::Fixture) -> Self {
        let mut sql = fixture.connect_file();
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_remote_delete_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='remote.delete.unknown' AND NEW.state='applied' THEN RAISE EXCEPTION 'owned fixture rejects original remote directory receipt after native effect'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_remote_delete_receipt BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_remote_delete_receipt();").unwrap();
        Self(sql)
    }
}
impl Drop for ReceiptFailure {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_remote_delete_receipt ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.reject_remote_delete_receipt();") {
            eprintln!("owned remote-delete receipt fixture cleanup failed: {error}");
        }
    }
}
fn assert_not_started(fixture: &fixture::Fixture, operation: &str) {
    let row = fixture.connect_file().query_one("SELECT e.state,e.receipt_json,NOT EXISTS(SELECT 1 FROM yichen_local_files.directory_effects d WHERE d.actor_binding=e.actor_binding AND d.operation_id=e.operation_id) FROM yichen_local_files.effects e WHERE e.operation_id=$1", &[&operation]).unwrap();
    assert_eq!(row.get::<_, String>(0), "rejected");
    assert!(row.get::<_, serde_json::Value>(1)["accepted_sequence"].as_u64().is_some());
    assert!(row.get::<_, bool>(2), "scope refusal is before durable start and native effect dispatch");
}

#[test]
#[ignore = "T4-owned standalone Ready bootstrap, no native business or PG server start"]
fn prepare_directory_remote_delete_owned_ready_fixture() { fixture::Fixture::prepare_directory_remote_delete(); }

#[test]
#[ignore = "T4-owned dedicated Ready PG and normal worker7, real A1 aggregate Delete fence and original actor recycle provenance"]
fn remote_directory_delete_uses_one_current_scope_fence_and_owner_recycle_provenance() {
    let fixture = fixture::Fixture::for_directory_remote_delete();
    for path in ["source/nested", "source/registered", "denied/hidden", "ancestor/lower", "stale/registered",
        "private-parent", "uncertain/nested", "destination"] { fs::create_dir_all(fixture.files.join(path)).unwrap(); }
    for index in 0..257 { fs::create_dir(fixture.files.join(format!("source/registered/item-{index:04}"))).unwrap(); }
    fs::write(fixture.files.join("source/nested/body.bin"), b"abcdefgh").unwrap();
    fs::write(fixture.files.join("denied/hidden/secret.bin"), b"not-visible").unwrap();
    fs::write(fixture.files.join("uncertain/nested/body.bin"), b"unknown-remote").unwrap();
    let owner = owner(&fixture.authorization); let actor = member(&fixture.authorization);
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("staged normal worker7"));
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION);
    assert_eq!(manifest["build"]["worker_proof"], false); assert_eq!(manifest["build"]["read_diagnostics"], false);
    let authorization = Arc::new(ScopedAuthorization { current: fixture.authorization.clone(), block_ack: AtomicBool::new(false), pause: Mutex::new(None) });
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let selected_source = manager.prepare_selected_file_source(&owner, "remote.private.source", &fixture.files.join("body.bin"), FileTransferLimits::default(), 900).unwrap();
    let selected = selected_source.describe().unwrap();
    let download = DownloadPreparationSource { source_id: fixture.authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone() },
        entry_ref: selected.object.object_id, expected_revision: selected.object.version, total_bytes: selected.total_bytes };
    let private_receiver = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files.join("private-parent"),
        "later.bin", "remote.private.receiver", &download, FileTransferLimits::default(), 901).unwrap();
    drop(private_receiver); drop(selected_source); idle(&manager);
    let root = manager.configure_root(&owner, "remote.root", "root", &fixture.connected(), false, None, false).unwrap();
    let mut mapped = serde_json::to_value(&root).unwrap(); mapped["source_kind"] = "mapped_drive".into();
    fixture.connect_file().execute("UPDATE yichen_local_files.roots SET binding_json=$2 WHERE root_id=$1", &[&root.root_id, &mapped]).unwrap();
    let root = manager.configure_private_control(&owner, "remote.private", "root").unwrap();
    let private_path = fixture.files.join(OsString::from_wide(&root.private_control.as_ref().unwrap().name_utf16));
    let owner_root = manager.enter_root(&owner, "root", 1000).unwrap();
    let mut targets = std::collections::BTreeMap::new();
    for name in ["source", "denied", "ancestor", "stale", "private-parent", "uncertain", "destination"] {
        let entry = child(&manager, &owner, &owner_root, name, 1001);
        targets.insert(name, bind(&manager, &owner, &entry, &format!("remote.bind.{name}"), 1002));
    }
    let source = child(&manager, &owner, &owner_root, "source", 1003);
    let nested = child(&manager, &owner, &source, "nested", 1003);
    let nested_target = bind(&manager, &owner, &nested, "remote.bind.nested", 1004);
    let registered = child(&manager, &owner, &source, "registered", 1003);
    bind(&manager, &owner, &registered, "remote.bind.registered", 1004);
    for (index, entry) in children(&manager, &owner, &registered, 1005).iter().enumerate() {
        bind(&manager, &owner, entry, &format!("remote.bind.item.{index}"), 1005);
    }
    let denied = child(&manager, &owner, &owner_root, "denied", 1006);
    let hidden = child(&manager, &owner, &denied, "hidden", 1006);
    let hidden_target = bind(&manager, &owner, &hidden, "remote.bind.hidden", 1007);
    let ancestor = child(&manager, &owner, &owner_root, "ancestor", 1006);
    let lower = child(&manager, &owner, &ancestor, "lower", 1006);
    let lower_target = bind(&manager, &owner, &lower, "remote.bind.lower", 1007);
    let stale = child(&manager, &owner, &owner_root, "stale", 1006);
    let stale_child = child(&manager, &owner, &stale, "registered", 1006);
    bind(&manager, &owner, &stale_child, "remote.bind.stale.child", 1007);
    let uncertain = child(&manager, &owner, &owner_root, "uncertain", 1006);
    bind(&manager, &owner, &child(&manager, &owner, &uncertain, "nested", 1006), "remote.bind.uncertain.child", 1007);
    let actions = vec![ServerFileAction::List, ServerFileAction::Delete, ServerFileAction::Download, ServerFileAction::ReadPreview];
    let mut rules: Vec<_> = targets.iter().map(|(name, target)| rule(&format!("allow-{name}"), target, actions.clone(), vec![])).collect();
    rules.push(rule("hidden-deny", &hidden_target, vec![], vec![ServerFileAction::List, ServerFileAction::Delete]));
    rules.push(rule("ancestor-deny", &targets["ancestor"], vec![], vec![ServerFileAction::Delete]));
    rules.push(rule("lower-allow", &lower_target, actions.clone(), vec![]));
    rules.push(rule("old-nested-download-deny", &nested_target, vec![], vec![ServerFileAction::Download]));
    fixture.authorization.set_member_policy(policy(rules), "remote.policy.initial");

    let remote_denied = manager.enter_published_directory(&actor, &targets["denied"].directory_anchor, 1010).unwrap();
    let visible = children(&manager, &actor, &remote_denied, 1010);
    assert!(!visible.iter().any(|entry| entry.display_name == "hidden"));
    let (refusal, deny_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&actor, &delete("remote.delete.descendant.denied", &remote_denied), 1011));
    assert_eq!(refusal, Err(FileError::Denied)); assert_not_started(&fixture, "remote.delete.descendant.denied");
    assert_eq!(deny_work.commands.list_requests, 0); assert_eq!(deny_work.commands.range_reads, 0);
    assert_eq!(fs::read(fixture.files.join("denied/hidden/secret.bin")).unwrap(), b"not-visible");
    let remote_lower = manager.enter_published_directory(&actor, &lower_target.directory_anchor, 1012).unwrap();
    assert_eq!(manager.mutate(&actor, &delete("remote.delete.ancestor.denied", &remote_lower), 1013), Err(FileError::Denied));
    let remote_private = manager.enter_published_directory(&actor, &targets["private-parent"].directory_anchor, 1014).unwrap();
    assert_eq!(manager.mutate(&actor, &delete("remote.delete.private.denied", &remote_private), 1015), Err(FileError::Conflict));
    assert_not_started(&fixture, "remote.delete.private.denied");
    idle(&manager);
    fs::rename(fixture.files.join("stale/registered"), fixture.files.join("escaped-registered")).unwrap();
    let remote_stale = manager.enter_published_directory(&actor, &targets["stale"].directory_anchor, 1016).unwrap();
    let refused = manager.mutate(&actor, &delete("remote.delete.stale.location", &remote_stale), 1017);
    assert!(matches!(refused, Err(FileError::NotFound | FileError::StaleReference | FileError::Unavailable)));
    assert_not_started(&fixture, "remote.delete.stale.location");
    assert!(fixture.files.join("escaped-registered").is_dir() && fixture.files.join("stale").is_dir());
    fixture.phase("remote-negative-scopes-complete");

    let current = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()), &fixture.authorization.member, 100).unwrap();
    let mut writer = fixture.connect_a1(); let writer_pid: i32 = writer.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    let writer_store = PostgresServerAuthorizationStore::new(writer, ServerAuthorizationCatalog::new(vec![], vec![]).unwrap());
    let writer_owner = ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone());
    let write_request = ServerAuthorizationWriteRequest { operation_id: "remote.policy.waits-s".into(), trace_id: "remote.delete.proof".into(),
        mutation: ServerAuthorizationMutation::EditMember { member_id: fixture.authorization.member.clone(), expected_revision: current.revision,
            snapshot: ServerAuthorizationSnapshot::default() } };
    let (entered_tx, entered_rx) = mpsc::channel(); let (proceed_tx, proceed_rx) = mpsc::channel();
    *authorization.pause.lock().unwrap() = Some(Pause { entered: entered_tx, proceed: proceed_rx });
    authorization.block_ack.store(true, Ordering::SeqCst);
    let remote_source = manager.enter_published_directory(&actor, &targets["source"].directory_anchor, 1018).unwrap();
    let expected = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("source")).unwrap().snapshot().unwrap();
    let deletion = delete("remote.delete.normal", &remote_source); let started = Instant::now();
    let delete_manager = manager.clone(); let delete_actor = actor.clone(); let delete_request = deletion.clone();
    let delete_thread = std::thread::spawn(move || yichen_file_worker::observe_worker_reads(|| delete_manager.mutate(&delete_actor, &delete_request, 1019)));
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let edit_thread = std::thread::spawn(move || writer_store.write(&writer_owner, &write_request, 100));
    let wait_deadline = Instant::now() + Duration::from_secs(5); let mut observer = fixture.connect_a1();
    loop {
        let wait: Option<String> = observer.query_one("SELECT wait_event_type FROM pg_stat_activity WHERE pid=$1", &[&writer_pid]).unwrap().get(0);
        if wait.as_deref() == Some("Lock") { break; }
        assert!(Instant::now() < wait_deadline, "actual correlated A1 writer did not wait on held Delete S fence");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!edit_thread.is_finished()); proceed_tx.send(()).unwrap();
    let (receipt, delete_work) = delete_thread.join().unwrap(); let receipt = receipt.unwrap();
    let edit_receipt = edit_thread.join().unwrap().unwrap(); let delete_us = started.elapsed().as_micros();
    assert_eq!(receipt.state, LocalFileEffectState::Applied); assert!(receipt.recycle_id.is_none() && receipt.entry.is_none());
    assert_eq!(delete_work.commands.list_requests, 0); assert_eq!(delete_work.commands.range_reads, 0); assert!(!fixture.files.join("source").exists());
    let stored = fixture.connect_file().query_one("SELECT actor_binding,receipt_json FROM yichen_local_files.effects WHERE operation_id='remote.delete.normal'", &[]).unwrap();
    let original_actor: String = stored.get(0); let original_receipt: serde_json::Value = stored.get(1);
    let recycle_id = original_receipt["recycle_id"].as_str().unwrap();
    let actual = yichen_file_native::NativeDirectory::open_trusted(&private_path.join(recycle_id)).unwrap().snapshot().unwrap();
    assert_eq!(actual.identity, expected.identity); assert_eq!(actual.creation_time, expected.creation_time);
    assert_eq!(fs::read(private_path.join(recycle_id).join("nested/body.bin")).unwrap(), b"abcdefgh");
    let plan = fixture.connect_file().query_one("SELECT manifest_json,phase FROM yichen_local_files.directory_effects WHERE operation_id='remote.delete.normal'", &[]).unwrap();
    let plan_json: serde_json::Value = plan.get(0);
    assert_eq!(plan_json["item_count"], 260); assert_eq!(plan_json["delete_scope"]["metadata_count"], 260);
    assert_eq!(plan_json["delete_scope"]["member_revision"], current.revision);
    assert!(serde_json::to_vec(&plan_json).unwrap().len() < 16 * 1024); assert_eq!(plan.get::<_, String>(1), "partial");
    let rows = fixture.connect_file().query_one("SELECT count(*),bool_and(a.state='recycled' AND a.permission_retired_at IS NOT NULL AND i.phase='source_recycled' AND i.accepted_sequence=q.sequence) FROM yichen_local_files.directory_effect_items i JOIN yichen_local_files.entity_anchors a ON a.anchor_id=i.item_json->>'anchor_id' JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE i.operation_id='remote.delete.normal'", &[]).unwrap();
    assert_eq!(rows.get::<_, i64>(0), 260); assert_eq!(rows.get::<_, Option<bool>>(1), Some(true));
    let (replay, replay_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&actor, &deletion, 1020));
    assert_eq!(replay.unwrap(), receipt); assert_eq!(replay_work.ipc_requests, 0);
    let (looked_up, lookup_work) = yichen_file_worker::observe_worker_reads(|| manager.lookup_effect(&actor, "remote.delete.normal"));
    assert_eq!(looked_up.unwrap().unwrap(), receipt); assert_eq!(lookup_work.ipc_requests, 0);
    assert!(matches!(manager.list_recycle(&actor, None, 64), Err(FileError::Denied)));
    let owner_page = manager.list_recycle(&owner, None, 64).unwrap(); assert_eq!(owner_page.entries.len(), 1);
    assert_eq!(owner_page.entries[0].recycle_id, recycle_id);
    authorization.block_ack.store(false, Ordering::SeqCst);
    let (_, ack_work) = yichen_file_worker::observe_worker_reads(|| manager.list_recycle(&owner, None, 64));
    assert_eq!(ack_work.ipc_requests, 0);
    let immutable = fixture.connect_file().query_one("SELECT receipt_json,d.phase FROM yichen_local_files.effects e JOIN yichen_local_files.directory_effects d USING(actor_binding,operation_id) WHERE operation_id='remote.delete.normal'", &[]).unwrap();
    assert_eq!(immutable.get::<_, serde_json::Value>(0), original_receipt); assert_eq!(immutable.get::<_, String>(1), "applied");
    fixture.phase("remote-known-effect-and-original-ack-complete");

    let destination = child(&manager, &owner, &owner_root, "destination", 1021);
    let restore = LocalFileRecycleRestoreRequest { operation_id: "remote.owner.restore".into(), recycle_id: recycle_id.into(),
        expected_revision: owner_page.entries[0].revision.clone(), parent_ref: destination.entry_ref.clone(), name: "restored".into() };
    assert_eq!(manager.restore_recycle(&actor, &restore, 1022), Err(FileError::Denied));
    let restored = manager.restore_recycle(&owner, &restore, 1023).unwrap(); assert_eq!(restored.state, LocalFileEffectState::Applied);
    assert_eq!(fs::read(fixture.files.join("destination/restored/nested/body.bin")).unwrap(), b"abcdefgh");
    let provenance = fixture.connect_file().query_one("SELECT manifest_json,e.actor_binding FROM yichen_local_files.directory_effects d JOIN yichen_local_files.effects e USING(actor_binding,operation_id) WHERE operation_id='remote.owner.restore'", &[]).unwrap();
    assert_eq!(provenance.get::<_, serde_json::Value>(0)["recycled_actor"], original_actor);
    assert_ne!(provenance.get::<_, String>(1), original_actor); assert!(manager.list_recycle(&owner, None, 64).unwrap().entries.is_empty());
    fixture.authorization.set_member_policy(policy(vec![rule("target-current", &targets["destination"],
        vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download, ServerFileAction::CreateFile], vec![]),
        rule("uncertain-current", &targets["uncertain"], actions, vec![])]), "remote.policy.current-parent");
    let remote_destination = manager.enter_published_directory(&actor, &targets["destination"].directory_anchor, 1024).unwrap();
    let remote_restored = child(&manager, &actor, &remote_destination, "restored", 1024);
    let remote_nested = child(&manager, &actor, &remote_restored, "nested", 1024);
    let remote_body = child(&manager, &actor, &remote_nested, "body.bin", 1024);
    assert!(remote_body.allowed_actions.contains(&ServerFileAction::Download));
    assert_eq!(manager.read_preview(&actor, &remote_body.entry_ref, &remote_body.revision, 8, 1025).unwrap(), b"abcdefgh");

    let uncertain = manager.enter_published_directory(&actor, &targets["uncertain"].directory_anchor, 1026).unwrap();
    let unknown_request = delete("remote.delete.unknown", &uncertain); let failure = ReceiptFailure::install(&fixture);
    assert_eq!(manager.mutate(&actor, &unknown_request, 1027), Err(FileError::EffectUncertain)); drop(failure);
    let unknown = manager.lookup_effect(&actor, "remote.delete.unknown").unwrap().unwrap();
    assert_eq!(unknown.state, LocalFileEffectState::ReconcileRequired); assert!(unknown.recycle_id.is_none() && unknown.entry.is_none());
    let unknown_plan: serde_json::Value = fixture.connect_file().query_one("SELECT manifest_json FROM yichen_local_files.directory_effects WHERE operation_id='remote.delete.unknown'", &[]).unwrap().get(0);
    let unknown_id = unknown_plan["recycle_id"].as_str().unwrap();
    assert!(!fixture.files.join("uncertain").exists());
    assert_eq!(fs::read(private_path.join(unknown_id).join("nested/body.bin")).unwrap(), b"unknown-remote");
    let (unknown_retry, unknown_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&actor, &unknown_request, 1028));
    assert_eq!(unknown_retry, Err(FileError::EffectUncertain)); assert_eq!(unknown_work.ipc_requests, 0);
    assert_eq!(manager.lookup_effect(&actor, "remote.delete.unknown").unwrap().unwrap(), unknown);
    assert!(manager.list_recycle(&owner, None, 64).unwrap().entries.is_empty());
    let (_, restore_work) = yichen_file_worker::observe_worker_reads(|| {
        let request = LocalFileRecycleRestoreRequest { operation_id: "remote.owner.unknown.fresh".into(), recycle_id: unknown_id.into(),
            expected_revision: uncertain.revision.clone(), parent_ref: destination.entry_ref.clone(), name: "forbidden-fresh".into() };
        assert_eq!(manager.restore_recycle(&owner, &request, 1029), Err(FileError::StaleReference));
    });
    assert_eq!(restore_work.ipc_requests, 0);
    let later = manager.mutate(&actor, &LocalFileMutationRequest { operation_id: "remote.later.valid".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: remote_destination.entry_ref.clone(), name: "after-unknown.bin".into() } }, 1030).unwrap();
    assert_eq!(later.state, LocalFileEffectState::Applied);
    assert!(later.accepted_sequence.unwrap() > unknown.accepted_sequence.unwrap());
    fixture.phase("remote-original-unknown-and-later-fifo-complete");
    let (lifecycle, close_us) = stop(manager);
    fs::write(fixture.root.join("directory-remote-delete-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "registered_metadata_count":260,"manifest_bytes":serde_json::to_vec(&plan_json).unwrap().len(),
        "aggregate_delete_combined_wall_us":delete_us,"a1_writer_pid":writer_pid,"a1_actual_writer_lock_wait":true,
        "policy_edit_receipt":edit_receipt,"remote_original_receipt":receipt,"stored_original_actor":original_actor,
        "owner_restore_receipt":restored,"remote_unknown_receipt":unknown,"later_fifo_receipt":later,
        "delete_list_calls":delete_work.commands.list_requests,"delete_range_reads":delete_work.commands.range_reads,
        "original_replay_ipc":replay_work.ipc_requests,"unknown_replay_ipc":unknown_work.ipc_requests,
        "worker_actual_exit":lifecycle.actual_exit(),"host_tail":lifecycle.snapshot(),"close_us":close_us
    })).unwrap()).unwrap();
}
