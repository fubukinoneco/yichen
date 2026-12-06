#![cfg(all(windows, feature = "read-diagnostics"))]

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

use self::owner as local_actor;
use sha2::{Digest, Sha256};
use std::{fs, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf,
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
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
fn delete(operation: &str, source: &LocalFileEntryView) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::Delete {
        entry_ref: source.entry_ref.clone(), expected_revision: source.revision.clone() } }
}
fn restore(operation: &str, recycled: &LocalFileRecycleEntry, parent: &LocalFileEntryView, name: &str) -> LocalFileRecycleRestoreRequest {
    LocalFileRecycleRestoreRequest { operation_id: operation.into(), recycle_id: recycled.recycle_id.clone(),
        expected_revision: recycled.revision.clone(), parent_ref: parent.entry_ref.clone(), name: name.into() }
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
        assert!(Instant::now() < deadline, "owned recycle handles did not release: {state:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn stop(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u128) {
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop(); let begun = Instant::now();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); let elapsed = begun.elapsed().as_micros(); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|value| value.host_io_threads != 0 || value.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "owned recycle worker host threads did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifecycle, elapsed)
}

struct RecycleAuthorization { current: Arc<authorization::RealAuthorization>, block_ack: AtomicBool }
impl LocalFileAuthorizationPort for RecycleAuthorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> { self.current.authorize(actor, target, action) }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor, checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_effect(actor, checks, effect)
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
        sql.batch_execute("CREATE FUNCTION yichen_local_files.reject_recycle_receipt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id IN ('recycle.unknown','restore.unknown') AND NEW.state='applied' THEN RAISE EXCEPTION 'owned fixture rejects original receipt after directory native effect'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_recycle_receipt BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.reject_recycle_receipt();").unwrap();
        Self(sql)
    }
}
impl Drop for ReceiptFailure {
    fn drop(&mut self) {
        if let Err(error) = self.0.batch_execute("DROP TRIGGER IF EXISTS reject_recycle_receipt ON yichen_local_files.effects; DROP FUNCTION IF EXISTS yichen_local_files.reject_recycle_receipt();") {
            eprintln!("owned recycle receipt fixture cleanup failed: {error}");
        }
    }
}

#[test]
#[ignore = "T4-owned standalone Ready bootstrap, no native business or PG server start"]
fn prepare_directory_recycle_owned_ready_fixture() { fixture::Fixture::prepare_directory_recycle(); }

#[test]
#[ignore = "T4-owned dedicated Ready PG and fixed normal protocol7 worker, owner directory recycle/restore and original unknown receipts"]
fn owner_directory_recycle_restore_keep_original_entities_rules_and_unknown_receipts() {
    let fixture = fixture::Fixture::for_directory_recycle();
    let registered_count = 257;
    for path in ["source/nested", "source/registered", "destination/collision", "uncertain/nested", "restore-source/nested", "private-parent"] {
        fs::create_dir_all(fixture.files.join(path)).unwrap();
    }
    for index in 0..registered_count { fs::create_dir(fixture.files.join(format!("source/registered/item-{index:04}"))).unwrap(); }
    fs::write(fixture.files.join("source/nested/body.bin"), b"abcdefgh").unwrap();
    fs::write(fixture.files.join("uncertain/nested/body.bin"), b"unknown-recycle").unwrap();
    fs::write(fixture.files.join("restore-source/nested/body.bin"), b"unknown-restore").unwrap();
    let owner = owner(&fixture.authorization); let actor = member(&fixture.authorization);
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("fixed normal protocol7 worker"));
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION);
    assert_eq!(manifest["build"]["worker_proof"], false); assert_eq!(manifest["build"]["read_diagnostics"], false);
    let authorization = Arc::new(RecycleAuthorization { current: fixture.authorization.clone(), block_ack: AtomicBool::new(false) });
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(executable.clone())).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let selected_source = manager.prepare_selected_file_source(&owner, "recycle.private.source", &fixture.files.join("body.bin"),
        FileTransferLimits::default(), 900).unwrap();
    let selected = selected_source.describe().unwrap();
    let source_binding = DownloadPreparationSource { source_id: fixture.authorization.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone() },
        entry_ref: selected.object.object_id, expected_revision: selected.object.version, total_bytes: selected.total_bytes };
    let private_receiver = manager.prepare_selected_download_receiver_durable(&owner, &fixture.files.join("private-parent"),
        "later.bin", "recycle.private.receiver", &source_binding, FileTransferLimits::default(), 901).unwrap();
    drop(private_receiver); drop(selected_source); idle(&manager);
    let (root, owner_root) = fixture.enter_legal_files(&manager, &owner, Some("recycle.private"), 990);
    let private_path = fixture.legal_private_path(&root.unwrap());
    let source = child(&manager, &owner, &owner_root, "source", 1001);
    let nested = child(&manager, &owner, &source, "nested", 1002);
    let registered = child(&manager, &owner, &source, "registered", 1003);
    let destination = child(&manager, &owner, &owner_root, "destination", 1004);
    let source_target = bind(&manager, &owner, &source, "recycle.bind.source", 1005);
    let nested_target = bind(&manager, &owner, &nested, "recycle.bind.nested", 1006);
    bind(&manager, &owner, &registered, "recycle.bind.registered", 1007);
    let destination_target = bind(&manager, &owner, &destination, "recycle.bind.destination", 1008);
    for (index, entry) in children(&manager, &owner, &registered, 1009).iter().enumerate() {
        bind(&manager, &owner, entry, &format!("recycle.bind.item.{index}"), 1009);
    }
    let actions = vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download];
    let policy = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        rule("source-allow", &source_target, actions.clone(), vec![]),
        rule("old-child-deny", &nested_target, vec![], vec![ServerFileAction::Download]),
        rule("target-parent", &destination_target, actions.clone(), vec![]) ] };
    fixture.authorization.set_member_policy(policy.clone(), "recycle.policy");
    let remote_source = manager.enter_published_directory(&actor, &source_target.directory_anchor, 1010).unwrap();
    let current_policy = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap();
    let private_parent = child(&manager, &owner, &owner_root, "private-parent", 1011);
    assert_eq!(manager.mutate(&owner, &delete("recycle.private.ancestor", &private_parent), 1012), Err(FileError::Conflict));
    assert!(fixture.files.join("private-parent").is_dir());
    assert!(matches!(manager.list_recycle(&actor, None, 64), Err(FileError::Denied)));
    assert!(matches!(manager.mutate(&actor, &delete("recycle.remote.denied", &remote_source), 1012), Err(FileError::Denied)));
    let expected = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("source")).unwrap().snapshot().unwrap();
    idle(&manager);
    authorization.block_ack.store(true, Ordering::SeqCst);
    let deletion = delete("recycle.normal", &source); let started = Instant::now();
    let (receipt, delete_work) = yichen_file_worker::observe_worker_reads(|| manager.mutate(&owner, &deletion, 1013));
    let delete_us = started.elapsed().as_micros(); let receipt = receipt.unwrap();
    assert_eq!(receipt.state, LocalFileEffectState::Applied); assert!(receipt.entry.is_none());
    let recycle_id = receipt.recycle_id.clone().unwrap();
    assert!(!fixture.files.join("source").exists());
    assert_eq!(fs::read(private_path.join(&recycle_id).join("nested/body.bin")).unwrap(), b"abcdefgh");
    assert_eq!(delete_work.commands.list_requests, 0); assert_eq!(delete_work.commands.range_reads, 0);
    assert_eq!(manager.mutate(&owner, &deletion, 1014).unwrap(), receipt);
    let set = fixture.connect_file().query_one("SELECT phase,manifest_json->>'item_count',octet_length(manifest_json::text) FROM yichen_local_files.directory_effects WHERE operation_id='recycle.normal'", &[]).unwrap();
    assert_eq!(set.get::<_, String>(0), "partial"); assert_eq!(set.get::<_, String>(1).parse::<usize>().unwrap(), registered_count + 3);
    let manifest_bytes: i32 = set.get(2); assert!(manifest_bytes < 16 * 1024);
    let rows = anchors(&fixture); let recycled_rows: Vec<_> = rows.iter().filter(|row| row["state"] == "recycled").collect();
    assert_eq!(recycled_rows.len(), registered_count + 3);
    assert!(recycled_rows.iter().all(|row| !row["permission_retired_at"].is_null()));
    assert!(manager.list(&actor, &LocalFileListRequest { directory_ref: remote_source.entry_ref, cursor: None, page_size: 64 }, 1014).is_err());
    assert!(manager.enter_published_directory(&actor, &source_target.directory_anchor, 1014).is_err());
    let (old, failed_ack) = yichen_file_worker::observe_worker_reads(|| manager.lookup_effect(&owner, "recycle.normal"));
    assert_eq!(old.unwrap().unwrap(), receipt); assert_eq!(failed_ack.ipc_requests, 0);
    authorization.block_ack.store(false, Ordering::SeqCst);
    let (old, successful_ack) = yichen_file_worker::observe_worker_reads(|| manager.lookup_effect(&owner, "recycle.normal"));
    assert_eq!(old.unwrap().unwrap(), receipt); assert_eq!(successful_ack.ipc_requests, 0);
    let recycled = manager.list_recycle(&owner, None, 1).unwrap(); assert!(recycled.next_cursor.is_none());
    let recycled = &recycled.entries[0]; assert_eq!(recycled.recycle_id, recycle_id); assert_eq!(recycled.name, "source");
    let remote_restore = restore("restore.remote", recycled, &destination, "remote");
    let (denied, remote_work) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle(&actor, &remote_restore, 1015));
    assert_eq!(denied, Err(FileError::Denied)); assert_eq!(remote_work.ipc_requests, 0);
    let before_refusal = anchors(&fixture);
    let collision = restore("restore.collision", recycled, &destination, "collision");
    assert_eq!(manager.restore_recycle(&owner, &collision, 1016), Err(FileError::Conflict));
    assert_eq!(anchors(&fixture), before_refusal, "known refusal restores all original recycled rows exactly");
    assert_eq!(manager.lookup_effect(&owner, "restore.collision").unwrap().unwrap().state, LocalFileEffectState::Rejected);
    let restoration = restore("restore.normal", recycled, &destination, "restored");
    idle(&manager); let started = Instant::now();
    let (restored, restore_work) = yichen_file_worker::observe_worker_reads(|| manager.restore_recycle(&owner, &restoration, 1017));
    let restore_us = started.elapsed().as_micros(); let restored = restored.unwrap();
    assert_eq!(restored.state, LocalFileEffectState::Applied);
    assert_eq!(restore_work.commands.list_requests, 0); assert_eq!(restore_work.commands.range_reads, 0);
    assert_eq!(manager.restore_recycle(&owner, &restoration, 1018).unwrap(), restored);
    assert_eq!(manager.lookup_effect(&owner, "recycle.normal").unwrap().unwrap(), receipt);
    assert!(manager.list_recycle(&owner, None, 64).unwrap().entries.is_empty());
    let actual = yichen_file_native::NativeDirectory::open_trusted(&fixture.files.join("destination/restored")).unwrap().snapshot().unwrap();
    assert_eq!(actual.identity, expected.identity); assert_eq!(actual.creation_time, expected.creation_time);
    assert!(!private_path.join(&recycle_id).exists());
    assert_eq!(fs::read(fixture.files.join("destination/restored/nested/body.bin")).unwrap(), b"abcdefgh");
    let saved = fixture.connect_file().query_one("SELECT count(*),bool_and(accepted_sequence=$1 AND evidence_json->>'recycled_operation'='recycle.normal' AND phase='destination_applied') FROM yichen_local_files.directory_effect_items WHERE operation_id='restore.normal'", &[&(restored.accepted_sequence.unwrap() as i64)]).unwrap();
    assert_eq!(saved.get::<_, i64>(0), (registered_count + 3) as i64); assert_eq!(saved.get::<_, Option<bool>>(1), Some(true));
    for operation in ["recycle.bind.source", "recycle.bind.nested"] {
        assert_eq!(manager.lookup_directory_binding(&owner, operation).unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Retired);
    }
    let after_policy = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap(); assert_eq!(current_policy, after_policy);
    let target = manager.enter_published_directory(&actor, &destination_target.directory_anchor, 1019).unwrap();
    let current = child(&manager, &actor, &target, "restored", 1020);
    let current_nested = child(&manager, &actor, &current, "nested", 1021);
    let body = child(&manager, &actor, &current_nested, "body.bin", 1022);
    let mut transfer = manager.transfer_source(&actor, &body.entry_ref, &body.revision, FileTransferLimits::default(), 1023).unwrap();
    let object = transfer.describe().unwrap().object; assert_eq!(transfer.read_chunk(&object, 0, 8).unwrap(), b"abcdefgh"); drop(transfer);
    let mut deny = policy; deny.file_rules.push(rule("target-ancestor-deny", &destination_target, vec![], vec![ServerFileAction::Download]));
    fixture.authorization.set_member_policy(deny, "recycle.target.deny");
    assert!(matches!(manager.transfer_source(&actor, &body.entry_ref, &body.revision, FileTransferLimits::default(), 1024), Err(FileError::Denied)));
    let uncertain = child(&manager, &owner, &owner_root, "uncertain", 1030);
    let uncertain_nested = child(&manager, &owner, &uncertain, "nested", 1031);
    bind(&manager, &owner, &uncertain, "recycle.bind.uncertain", 1032);
    bind(&manager, &owner, &uncertain_nested, "recycle.bind.uncertain.nested", 1033);
    let restore_source = child(&manager, &owner, &owner_root, "restore-source", 1034);
    let restore_nested = child(&manager, &owner, &restore_source, "nested", 1035);
    bind(&manager, &owner, &restore_source, "recycle.bind.restore", 1036);
    bind(&manager, &owner, &restore_nested, "recycle.bind.restore.nested", 1037);
    let restore_delete = manager.mutate(&owner, &delete("recycle.for.restore", &restore_source), 1038).unwrap();
    let restore_record = manager.list_recycle(&owner, None, 64).unwrap().entries.into_iter()
        .find(|entry| entry.recycle_id == restore_delete.recycle_id.as_ref().unwrap().as_str()).unwrap();
    let unknown_restore = restore("restore.unknown", &restore_record, &destination, "unknown-restored");
    let unknown_delete = delete("recycle.unknown", &uncertain);
    idle(&manager); let failure = ReceiptFailure::install(&fixture);
    assert_eq!(manager.mutate(&owner, &unknown_delete, 1039), Err(FileError::EffectUncertain));
    assert_eq!(manager.restore_recycle(&owner, &unknown_restore, 1040), Err(FileError::EffectUncertain));
    let unknown_receipt = manager.lookup_effect(&owner, "recycle.unknown").unwrap().unwrap();
    let unknown_restore_receipt = manager.lookup_effect(&owner, "restore.unknown").unwrap().unwrap();
    assert_eq!(unknown_receipt.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(unknown_restore_receipt.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.entity_anchors WHERE state='moving'", &[]).unwrap().get::<_, i64>(0), 4);
    let uncertain_recycle_id: String = fixture.connect_file().query_one("SELECT manifest_json->>'recycle_id' FROM yichen_local_files.directory_effects WHERE operation_id='recycle.unknown'", &[]).unwrap().get(0);
    assert_eq!(fs::read(private_path.join(&uncertain_recycle_id).join("nested/body.bin")).unwrap(), b"unknown-recycle");
    assert_eq!(fs::read(fixture.files.join("destination/unknown-restored/nested/body.bin")).unwrap(), b"unknown-restore");
    assert!(manager.list_recycle(&owner, None, 64).unwrap().entries.is_empty());
    drop(failure); let (first, first_exit_us) = stop(manager);
    // External movement is simulated solely after worker exit in this owned fixture.
    fs::rename(private_path.join(&uncertain_recycle_id), fixture.files.join("external-recycle")).unwrap();
    fs::rename(fixture.files.join("external-recycle/nested"), fixture.files.join("external-recycle-child")).unwrap();
    fs::rename(fixture.files.join("destination/unknown-restored"), fixture.files.join("external-restore")).unwrap();
    fs::create_dir(fixture.files.join("uncertain")).unwrap();
    fs::create_dir(fixture.files.join("destination/unknown-restored")).unwrap();
    let restarted = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization, fixture.binding(),
        FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&restarted);
    let (replay_delete, replay_delete_work) = yichen_file_worker::observe_worker_reads(|| restarted.mutate(&owner, &unknown_delete, 1050));
    assert_eq!(replay_delete, Err(FileError::EffectUncertain)); assert_eq!(replay_delete_work.ipc_requests, 0);
    let (replay_restore, replay_restore_work) = yichen_file_worker::observe_worker_reads(|| restarted.restore_recycle(&owner, &unknown_restore, 1051));
    assert_eq!(replay_restore, Err(FileError::EffectUncertain)); assert_eq!(replay_restore_work.ipc_requests, 0);
    assert_eq!(restarted.lookup_effect(&owner, "recycle.unknown").unwrap().unwrap(), unknown_receipt);
    assert_eq!(restarted.lookup_effect(&owner, "restore.unknown").unwrap().unwrap(), unknown_restore_receipt);
    assert_eq!(restarted.lookup_effect(&owner, "recycle.for.restore").unwrap().unwrap(), restore_delete);
    let (_, root_ref) = fixture.enter_legal_files(&restarted, &owner, None, 1052);
    let visible = children(&restarted, &owner, &root_ref, 1053);
    for name in ["external-recycle", "external-recycle-child", "external-restore", "uncertain"] {
        assert!(!visible.iter().any(|entry| entry.display_name == name), "entity/registered descendant/slot isolation survives Windows movement: {name}");
    }
    let destination = child(&restarted, &owner, &root_ref, "destination", 1054);
    assert!(!children(&restarted, &owner, &destination, 1055).iter().any(|entry| entry.display_name == "unknown-restored"));
    assert_eq!(restarted.mutate(&owner, &LocalFileMutationRequest { operation_id: "recycle.unknown.slot".into(),
        mutation: LocalFileMutation::Mkdir { parent_ref: root_ref.entry_ref.clone(), name: "UnCertain".into() } }, 1056), Err(FileError::Denied));
    let forbidden_fresh_restore = restore("restore.forbidden.fresh", &restore_record, &destination, "fresh");
    assert_eq!(restarted.restore_recycle(&owner, &forbidden_fresh_restore, 1057), Err(FileError::StaleReference));
    let later = restarted.mutate(&owner, &LocalFileMutationRequest { operation_id: "recycle.later".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: root_ref.entry_ref, name: "later.bin".into() } }, 1058).unwrap();
    assert!(later.accepted_sequence.unwrap() > unknown_restore_receipt.accepted_sequence.unwrap());
    assert_eq!(fs::read(fixture.files.join("external-recycle-child/body.bin")).unwrap(), b"unknown-recycle");
    assert_eq!(fs::read(fixture.files.join("external-restore/nested/body.bin")).unwrap(), b"unknown-restore");
    let (second, second_exit_us) = stop(restarted);
    fs::write(fixture.root.join("directory-recycle-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "recycled":receipt,"restored":restored,"unknown_recycle":unknown_receipt,"unknown_restore":unknown_restore_receipt,
        "original_delete_for_unknown_restore":restore_delete,"later":later,"registered_locations":registered_count + 3,
        "manifest_bytes":manifest_bytes,"recycle_with_metadata_transactions_us":delete_us,"restore_with_metadata_transactions_us":restore_us,
        "recycle_commands":delete_work.commands,"restore_commands":restore_work.commands,
        "failed_ack_lookup_ipc":failed_ack.ipc_requests,"successful_ack_lookup_ipc":successful_ack.ipc_requests,
        "restart_delete_ipc":replay_delete_work.ipc_requests,"restart_restore_ipc":replay_restore_work.ipc_requests,
        "first_actual_exit":first.actual_exit(),"second_actual_exit":second.actual_exit(),
        "first_exit_us":first_exit_us,"second_exit_us":second_exit_us,
        "first_host_threads":first.snapshot().map(|snapshot|(snapshot.host_io_threads,snapshot.host_supervisor_threads)),
        "second_host_threads":second.snapshot().map(|snapshot|(snapshot.host_io_threads,snapshot.host_supervisor_threads))
    })).unwrap()).unwrap();
}
