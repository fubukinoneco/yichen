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
use yichen_transfer::core::{TransferSource, CoreError};

fn unique() -> String {
    let mut value = [0; 16]; getrandom::fill(&mut value).unwrap();
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(value: &[u8]) -> String { format!("{:x}", Sha256::digest(value)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}

struct DirectoryAuthorization {
    current: Arc<authorization::RealAuthorization>,
    block_projection: Mutex<Option<String>>,
    block_reconciliation: AtomicBool,
    retire_calls: AtomicUsize,
}
impl LocalFileAuthorizationPort for DirectoryAuthorization {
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
        self.current.fenced_root_change(actor, published, &mut || {
            let receipt = effect()?;
            if self.block_projection.lock().unwrap().as_deref() == Some(receipt.operation_id.as_str()) {
                return Err(FileError::EffectUncertain);
            }
            Ok(receipt)
        })
    }
    fn fenced_directory_binding_reconciliation(&self, actor: &TrustedFileActor,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.retire_calls.fetch_add(1, Ordering::SeqCst);
        if self.block_reconciliation.load(Ordering::SeqCst) { return Err(FileError::EffectUncertain); }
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
fn list(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, now: u64) -> LocalFileListPage {
    manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None, page_size: 64 }, now).unwrap()
}
fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView, name: &str, now: u64) -> LocalFileEntryView {
    list(manager, actor, parent, now).entries.into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn bind(manager: &LocalFileManager, owner: &TrustedFileActor, directory: &LocalFileEntryView, operation: &str, now: u64)
    -> LocalFileDirectoryBindingReceipt {
    manager.register_directory_binding(owner, &LocalFileDirectoryBindingRequest { operation_id: operation.into(),
        directory_ref: directory.entry_ref.clone(), expected_revision: directory.revision.clone(), display_name: operation.into() }, now).unwrap()
}
fn rule(id: &str, target: &LocalFileDirectoryTarget, allow: Vec<ServerFileAction>, deny: Vec<ServerFileAction>) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
        definition_version: target.definition_version, directory_anchor: target.directory_anchor.clone(), include_descendants: true, allow, deny }
}
fn policy(rules: Vec<ServerFileAuthorizationRule>) -> ServerAuthorizationSnapshot {
    ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: rules }
}
fn entries(manager: &LocalFileManager, actor: &TrustedFileActor) -> LocalFilePublishedEntriesPage {
    manager.published_entries(actor, &LocalFilePublishedEntriesRequest { after: None, page_size: 64 }).unwrap()
}

fn owner_navigation_keeps_live_caps(manager: &LocalFileManager, owner: &TrustedFileActor, now: u64) {
    let root = manager.known_root_views(owner).unwrap().into_iter().find(|root| root.root_id == "root").unwrap();
    let selector = LocalFilePublishedEntrySelector::Root { root_id: root.root_id, security_generation: root.security_generation };
    let a = manager.open_browse_view(owner, now).unwrap();
    let b = manager.open_browse_view(owner, now).unwrap();
    let a_root = manager.enter_published_entry_in_browse_view(owner, &selector, &a, now).unwrap();
    let b_root = manager.enter_published_entry_in_browse_view(owner, &selector, &b, now).unwrap();
    let read = |view: &LocalFileViewLease, directory: &LocalFileEntryView| manager.list_in_browse_view(owner,
        &LocalFileListRequest { directory_ref: directory.entry_ref.clone(), cursor: None, page_size: 64 }, view, now).unwrap();
    let a_small = read(&a, &a_root).entries.into_iter().find(|entry| entry.display_name == "small").unwrap();
    let b_small = read(&b, &b_root).entries.into_iter().find(|entry| entry.display_name == "small").unwrap();
    assert!(matches!(manager.navigate_browse_directory(owner, &a, &b_small.entry_ref, now), Err(FileError::Denied)));
    manager.validate_browse_view(owner, &a, now).unwrap();
    let generation = manager.native_worker_snapshot().unwrap().generation;
    let small = manager.navigate_browse_directory(owner, &a, &a_small.entry_ref, now).unwrap();
    assert_eq!(small.view.page_generation, a.page_generation + 1);
    assert_eq!(manager.validate_browse_view(owner, &a, now), Err(FileError::StaleReference));
    let child = read(&small.view, &small.directory).entries.into_iter().find(|entry| entry.display_name == "child-0000").unwrap();
    let child = manager.navigate_browse_directory(owner, &small.view, &child.entry_ref, now).unwrap();
    assert!(read(&child.view, &child.directory).entries.iter().any(|entry| entry.display_name == "nested.bin"));
    let refreshed = manager.refresh_browse_directory(owner, &child.view, now).unwrap();
    assert_eq!(manager.validate_browse_view(owner, &child.view, now), Err(FileError::StaleReference));
    assert!(read(&refreshed.view, &refreshed.directory).entries.iter().any(|entry| entry.display_name == "nested.bin"));
    let small = manager.parent_browse_directory(owner, &refreshed.view, now).unwrap();
    assert_eq!(small.directory.display_name, "small");
    assert!(read(&small.view, &small.directory).entries.iter().any(|entry| entry.display_name == "child-0000"));
    let top = manager.parent_browse_directory(owner, &small.view, now).unwrap();
    assert!(read(&top.view, &top.directory).entries.iter().any(|entry| entry.display_name == "small"));
    assert!(read(&b, &b_root).entries.iter().any(|entry| entry.display_name == "small"), "the other window retains its own view");
    manager.close_browse_view(owner, &top.view, now).unwrap();
    assert_eq!(manager.validate_browse_view(owner, &top.view, now), Err(FileError::StaleReference));
    assert!(read(&b, &b_root).entries.iter().any(|entry| entry.display_name == "small"));
    manager.close_browse_view(owner, &b, now).unwrap();
    assert_eq!(manager.native_worker_snapshot().unwrap().generation, generation, "navigation cannot reactivate a lost cap or worker");
}

#[test]
#[ignore = "fresh initdb only, exclusive supervised owned setup; no PG start or directory business"]
fn directory_model_prepare_exact_owned_ready_fixture() {
    fixture::Fixture::prepare_directory_permission();
}

#[test]
#[ignore = "one owned PG + normal protocol6 worker; new sparse directory ACL/retirement model, no SMB/cross-volume/UI"]
fn directory_model_real_a1_sparse_list_parent_inheritance_and_original_receipts() {
    let fixture = fixture::Fixture::for_directory_permission();
    fs::write(fixture.files.join("small/child-0000/nested.bin"), b"abcdefgh").unwrap();
    fs::create_dir_all(fixture.files.join("small/roundtrip/old-child")).unwrap();
    fs::create_dir_all(fixture.files.join("small/roundtrip/new-child")).unwrap();
    fs::write(fixture.files.join("small/roundtrip/new-child/new.bin"), b"abcdefgh").unwrap();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let port = Arc::new(DirectoryAuthorization { current: fixture.authorization.clone(),
        block_projection: Mutex::new(None), block_reconciliation: AtomicBool::new(false), retire_calls: AtomicUsize::new(0) });
    let worker = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal protocol6 worker"));
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), port.clone(), fixture.binding(),
        FileWorkerConfig::production(worker)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let before_discovery = manager.native_worker_snapshot().unwrap();
    assert!(manager.discover_root_views(&owner, 70_000_000).unwrap().iter().all(|root|
        root.kind == LocalFileRootKind::LogicalDrive && root.entry_ref.is_none() && root.security_generation == 0));
    let after_discovery = manager.native_worker_snapshot().unwrap();
    assert_eq!(after_discovery.retained_objects, before_discovery.retained_objects);
    assert_eq!(after_discovery.generation, before_discovery.generation, "This PC reads only logical indexes");
    manager.attach_shared_source(&owner, "attach.source", &fixture.authorization.workspace, 0).unwrap();
    let root = manager.configure_root(&owner, "configure.root", "root", &fixture.connected(), false, None, false).unwrap();
    // This synthetic subtree substitutes only the owned source, never a real drive.
    let mut mapped = serde_json::to_value(&root).unwrap(); mapped["source_kind"] = "mapped_drive".into();
    fixture.connect_file().execute("UPDATE yichen_local_files.roots SET binding_json=$2 WHERE root_id=$1", &[&root.root_id, &mapped]).unwrap();
    manager.configure_private_control(&owner, "private.control", "root").unwrap();
    owner_navigation_keeps_live_caps(&manager, &owner, 70_000_001);
    fixture.phase("owner-navigation-live-cap-lifecycle");
    let owner_root = manager.enter_root(&owner, "root", 70_000_001).unwrap();
    let small = child(&manager, &owner, &owner_root, "small", 70_000_002);
    let large = child(&manager, &owner, &owner_root, "large", 70_000_003);
    let nested = child(&manager, &owner, &small, "child-0000", 70_000_004);
    let small_binding = bind(&manager, &owner, &small, "bind.small", 70_000_005);
    let small_target = small_binding.target.unwrap();
    let large_target = bind(&manager, &owner, &large, "bind.large", 70_000_006).target.unwrap();
    *port.block_projection.lock().unwrap() = Some("bind.nested".into());
    let pending = bind(&manager, &owner, &nested, "bind.nested", 70_000_007);
    assert_eq!(pending.effect.state, LocalFileEffectState::Applied);
    assert_eq!(pending.catalog_state, LocalFileDirectoryCatalogState::Pending); assert!(pending.target.is_none());
    let pending_page = manager.pending_publications(&owner, &LocalFilePendingPublicationsRequest { after: None, page_size: 64 }).unwrap();
    assert_eq!(pending_page.pending.len(), 1); assert_eq!(pending_page.pending[0].kind, LocalFilePublicationKind::DirectoryBinding);
    assert_eq!(pending_page.pending[0].operation_id, pending.effect.operation_id);
    assert_eq!(pending_page.pending[0].effect_state, LocalFileEffectState::Applied);
    assert_eq!(pending_page.pending[0].availability, LocalFileAvailability::Unchecked,
        "the original pre-admission intent must be reconstructed with its original committed FIFO sequence");
    let pending_original = fixture.connect_file().query_one(
        "SELECT e.actor_binding,e.intent_json,e.receipt_json,a.location_json,q.sequence FROM yichen_local_files.entity_anchors a JOIN yichen_local_files.effects e ON e.actor_binding=a.pending_catalog_actor AND e.operation_id=a.pending_catalog_operation JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE a.pending_catalog_operation=$1",
        &[&pending.effect.operation_id]).unwrap();
    let original_actor: String = pending_original.get(0);
    let original_intent: serde_json::Value = pending_original.get(1);
    let original_receipt: serde_json::Value = pending_original.get(2);
    let committed_location: serde_json::Value = pending_original.get(3);
    let original_sequence: i64 = pending_original.get(4);
    assert_eq!(pending.effect.accepted_sequence, Some(u64::try_from(original_sequence).unwrap()));
    assert!(original_intent["directory_binding"]["location_json"].get("registered_sequence").is_none());
    assert_eq!(committed_location["registered_sequence"], serde_json::json!(original_sequence));
    assert_eq!(original_receipt, serde_json::to_value(&pending.effect).unwrap());
    *port.block_projection.lock().unwrap() = None;
    let confirmed = manager.lookup_directory_binding(&owner, "bind.nested").unwrap().unwrap();
    assert_eq!(confirmed.effect, pending.effect, "ACK recovery preserves original ID and FIFO sequence");
    assert_eq!(confirmed.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert!(manager.pending_publications(&owner, &LocalFilePendingPublicationsRequest { after: None, page_size: 64 }).unwrap().pending.is_empty());
    let acknowledged_original = fixture.connect_file().query_one(
        "SELECT intent_json,receipt_json FROM yichen_local_files.effects WHERE actor_binding=$1 AND operation_id=$2",
        &[&original_actor, &pending.effect.operation_id]).unwrap();
    assert_eq!(acknowledged_original.get::<_, serde_json::Value>(0), original_intent);
    assert_eq!(acknowledged_original.get::<_, serde_json::Value>(1), original_receipt,
        "pending availability and catalog ACK never rewrite the original intent or effect receipt");
    let nested_target = confirmed.target.unwrap();
    fixture.phase("original-bindings-and-ack");
    assert!(nested_target.directory_anchor.starts_with("loc:"));
    assert!(entries(&manager, &actor).entries.is_empty(), "registration is not a grant");
    assert!(matches!(manager.enter_root(&actor, "root", 70_000_008), Err(FileError::Denied)));
    assert!(matches!(manager.register_directory_binding(&actor, &LocalFileDirectoryBindingRequest {
        operation_id: "remote.bind".into(), directory_ref: nested.entry_ref.clone(), expected_revision: nested.revision.clone(), display_name: "No".into() }, 70_000_008), Err(FileError::Denied)));
    let file = child(&manager, &owner, &nested, "nested.bin", 70_000_008);
    assert!(matches!(manager.register_directory_binding(&owner, &LocalFileDirectoryBindingRequest {
        operation_id: "file.bind".into(), directory_ref: file.entry_ref, expected_revision: file.revision, display_name: "No".into() }, 70_000_008), Err(FileError::Conflict)));

    let all = vec![ServerFileAction::List, ServerFileAction::Download, ServerFileAction::ReadPreview, ServerFileAction::CreateFile];
    fixture.authorization.set_member_policy(policy(vec![rule("deep", &nested_target, all.clone(), vec![])]), "grant.deep");
    assert_eq!(entries(&manager, &actor).entries.len(), 1, "deep List maps outward through NoGrant ancestors");
    let remote = manager.enter_published_directory(&actor, &nested_target.directory_anchor, 70_000_009).unwrap();
    let remote_file = child(&manager, &actor, &remote, "nested.bin", 70_000_010);
    let mut source = manager.transfer_source(&actor, &remote_file.entry_ref, &remote_file.revision, FileTransferLimits::default(), 70_000_011).unwrap();
    let object = source.describe().unwrap().object;
    assert_eq!(source.read_chunk(&object, 0, 4).unwrap(), b"abcd", "files inherit the exact directory parent");
    fixture.authorization.set_member_policy(policy(vec![rule("write", &nested_target, vec![ServerFileAction::CreateFile], vec![])]), "grant.write.only");
    assert!(entries(&manager, &actor).entries.is_empty());
    assert!(matches!(manager.enter_published_directory(&actor, &nested_target.directory_anchor, 70_000_012), Err(FileError::Denied)));
    fixture.authorization.set_member_policy(policy(vec![rule("parent.deny.list", &small_target, vec![], vec![ServerFileAction::List]),
        rule("child", &nested_target, all.clone(), vec![])]), "deny.ancestor.list");
    assert!(entries(&manager, &actor).entries.is_empty(), "child List cannot skip an explicit ancestor deny");
    assert_eq!(source.read_chunk(&object, 4, 4).unwrap(), b"efgh", "List denial does not invent a Download denial");
    fixture.authorization.set_member_policy(policy(vec![rule("parent", &small_target, vec![ServerFileAction::List], vec![ServerFileAction::Download]),
        rule("child", &nested_target, all.clone(), vec![])]), "deny.ancestor.download");
    assert!(matches!(source.read_chunk(&object, 0, 4), Err(CoreError::AuthorizationDenied)));
    fixture.phase("strict-list-and-action-specific-deny");

    fixture.authorization.set_member_policy(policy(vec![rule("small", &small_target, all.clone(), vec![]),
        rule("large", &large_target, all.clone(), vec![]), rule("old.special", &nested_target, vec![ServerFileAction::List], vec![ServerFileAction::Download])]), "grant.parents.old.special");
    assert_eq!(entries(&manager, &actor).entries.len(), 2, "visible parent paths deduplicate outward child entries");
    let saved_policy = fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()), &fixture.authorization.member, 100).unwrap();
    fs::rename(fixture.files.join("small/child-0000"), fixture.files.join("large/moved")).unwrap();
    let retire_before = port.retire_calls.load(Ordering::SeqCst);
    let moved = child(&manager, &owner, &large, "moved", 70_000_014);
    assert_eq!(port.retire_calls.load(Ordering::SeqCst), retire_before, "owner fresh list must not connect to shared authorization maintenance");
    let retired_view = manager.lookup_directory_binding(&owner, "bind.nested").unwrap().unwrap();
    assert_eq!(retired_view.effect, confirmed.effect);
    assert_eq!(retired_view.catalog_state, LocalFileDirectoryCatalogState::Retired); assert!(retired_view.target.is_none());
    let fresh_large = manager.enter_published_directory(&actor, &large_target.directory_anchor, 70_000_015).unwrap();
    let fresh_moved = child(&manager, &actor, &fresh_large, "moved", 70_000_016);
    let fresh_file = child(&manager, &actor, &fresh_moved, "nested.bin", 70_000_017);
    let mut inherited = manager.transfer_source(&actor, &fresh_file.entry_ref, &fresh_file.revision, FileTransferLimits::default(), 70_000_018).unwrap();
    let inherited_object = inherited.describe().unwrap().object;
    assert_eq!(inherited.read_chunk(&inherited_object, 0, 8).unwrap(), b"abcdefgh", "new parent grants replace only the retired special location");
    assert!(source.read_chunk(&object, 0, 4).is_err(), "original source never retargets to the new route");
    assert!(manager.enter_published_directory(&actor, &nested_target.directory_anchor, 70_000_019).is_err());
    assert_eq!(fixture.authorization.store.load_member_authorization(&ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()), &fixture.authorization.member, 100).unwrap(), saved_policy,
        "retirement never rewrites the member's copied snapshot");
    let rebound = bind(&manager, &owner, &moved, "bind.moved", 70_000_020);
    assert_ne!(rebound.target.as_ref().unwrap().directory_anchor, nested_target.directory_anchor);
    let rebound_target = rebound.target.as_ref().unwrap();
    fixture.authorization.set_member_policy(policy(vec![rule("small", &small_target, all.clone(), vec![]),
        rule("large", &large_target, all.clone(), vec![]),
        rule("new.special.deny", rebound_target, vec![ServerFileAction::List], vec![ServerFileAction::Download])]), "grant.new.location.deny");
    assert!(source.read_chunk(&object, 0, 4).is_err());
    assert!(inherited.read_chunk(&inherited_object, 0, 4).is_err());
    let rebound_after_old_refs = manager.lookup_directory_binding(&owner, "bind.moved").unwrap().unwrap();
    assert_eq!(rebound_after_old_refs, rebound, "held old routes must not retire a newly registered location deny");
    fixture.phase("move-inheritance-and-new-deny-kept");
    let deny_directory = manager.enter_published_directory(&actor, &rebound_target.directory_anchor, 70_000_020).unwrap();
    let denied_file = child(&manager, &actor, &deny_directory, "nested.bin", 70_000_020);
    assert!(matches!(manager.transfer_source(&actor, &denied_file.entry_ref, &denied_file.revision,
        FileTransferLimits::default(), 70_000_020), Err(FileError::Denied)));
    drop(inherited); drop(source);
    fs::write(fixture.files.join("large/moved/nested.bin"), b"ijklmnop").unwrap();
    let _ = list(&manager, &owner, &moved, 70_000_021);
    assert_eq!(manager.lookup_directory_binding(&owner, "bind.moved").unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Confirmed,
        "content/mtime changes do not retire a directory loc");
    fs::rename(fixture.files.join("large/moved"), fixture.files.join("large/replaced-away")).unwrap();
    fs::create_dir(fixture.files.join("large/moved")).unwrap();
    let calls_before_replacement = port.retire_calls.load(Ordering::SeqCst);
    let replacement = child(&manager, &owner, &large, "moved", 70_000_022);
    assert_eq!(port.retire_calls.load(Ordering::SeqCst), calls_before_replacement);
    let replacement_binding = bind(&manager, &owner, &replacement, "bind.replacement", 70_000_023);
    assert_ne!(replacement_binding.target.as_ref().unwrap().directory_anchor, rebound.target.as_ref().unwrap().directory_anchor);
    assert_eq!(manager.lookup_directory_binding(&owner, "bind.moved").unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Retired);
    assert!(matches!(manager.enter_published_directory(&actor, &nested_target.directory_anchor.replacen("loc:", "dir:", 1), 70_000_022), Err(FileError::InvalidRequest)));
    let legacy = manager.configure_root(&owner, "legacy.register", "legacy", &fixture.connected(), false, None, false).unwrap();
    assert_eq!(legacy.source_kind, RootSourceKind::LegacySubtree);
    assert!(matches!(manager.enter_root(&actor, "legacy", 70_000_023), Err(FileError::Denied)), "legacy same-volume history is not a second permission namespace");
    let replacement_target = replacement_binding.target.as_ref().unwrap();
    let replacement_id = replacement_target.directory_anchor.split(':').nth(1).unwrap();
    let original_location: serde_json::Value = fixture.connect_file().query_one(
        "SELECT location_json FROM yichen_local_files.entity_anchors WHERE anchor_id=$1", &[&replacement_id]).unwrap().get(0);
    fixture.connect_file().execute("UPDATE yichen_local_files.entity_anchors SET location_json=location_json-'registered_sequence' WHERE anchor_id=$1",
        &[&replacement_id]).unwrap();
    assert!(matches!(manager.enter_published_directory(&actor, &replacement_target.directory_anchor, 70_000_024), Err(FileError::Unavailable)));
    let missing_sequence_receipt = manager.lookup_directory_binding(&owner, "bind.replacement").unwrap().unwrap();
    assert_eq!(missing_sequence_receipt.effect, replacement_binding.effect);
    assert_eq!(missing_sequence_receipt.catalog_state, LocalFileDirectoryCatalogState::Pending);
    let unknown_calls = port.retire_calls.load(Ordering::SeqCst);
    let _ = list(&manager, &owner, &large, 70_000_024);
    assert_eq!(port.retire_calls.load(Ordering::SeqCst), unknown_calls, "old JSON cannot start A1 maintenance from personal browse");
    let unknown_retirement: Option<i64> = fixture.connect_file().query_one(
        "SELECT permission_retired_at FROM yichen_local_files.entity_anchors WHERE anchor_id=$1", &[&replacement_id]).unwrap().get(0);
    assert!(unknown_retirement.is_none(), "missing sequence is unknown, not proved change");
    fixture.phase("replacement-and-unknown-sequence");
    fixture.connect_file().execute("UPDATE yichen_local_files.entity_anchors SET location_json=$2 WHERE anchor_id=$1",
        &[&replacement_id, &original_location]).unwrap();
    let roundtrip = child(&manager, &owner, &small, "roundtrip", 70_000_025);
    let roundtrip_binding = bind(&manager, &owner, &roundtrip, "bind.roundtrip", 70_000_026);
    let roundtrip_target = roundtrip_binding.target.as_ref().unwrap();
    let old_child = child(&manager, &owner, &roundtrip, "old-child", 70_000_027);
    let old_child_binding = bind(&manager, &owner, &old_child, "bind.roundtrip.old-child", 70_000_028);
    fixture.authorization.set_member_policy(policy(vec![rule("small", &small_target, all.clone(), vec![]),
        rule("large", &large_target, all.clone(), vec![]), rule("roundtrip", roundtrip_target, all.clone(), vec![])]), "grant.roundtrip.old.location");
    fs::rename(fixture.files.join("small/roundtrip"), fixture.files.join("large/roundtrip-moved")).unwrap();
    let roundtrip_id = roundtrip_target.directory_anchor.split(':').nth(1).unwrap();
    let expected: serde_json::Value = fixture.connect_file().query_one(
        "SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a WHERE anchor_id=$1", &[&roundtrip_id]).unwrap().get(0);
    let through: i64 = fixture.connect_file().query_one(
        "SELECT COALESCE((SELECT MIN(sequence)-1 FROM yichen_local_files.effect_queue WHERE state<>'finished'),next_sequence-1) FROM yichen_local_files.effect_sequence WHERE singleton=true",
        &[]).unwrap().get(0);
    let pending_proof = serde_json::json!({"directory_binding_retirement":{"expected":expected,"through_sequence":through}});
    let pending_digest = sha(&serde_json::to_vec(&pending_proof).unwrap());
    let pending_operation = format!("binding-retire.{pending_digest}");
    let pending_actor: String = fixture.connect_file().query_one(
        "SELECT actor_binding FROM yichen_local_files.effects WHERE operation_id='bind.roundtrip' AND state='applied'", &[]).unwrap().get(0);
    let wrong_digest = "f".repeat(64); assert_ne!(wrong_digest, pending_digest);
    // Only this owned unadmitted proof row is made conflicting. No receipt,
    // native effect or user metadata is edited by the fault injection.
    fixture.connect_file().execute(
        "INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state) VALUES($1,$2,$3,$4,'prepared')",
        &[&pending_actor, &pending_operation, &wrong_digest, &pending_proof]).unwrap();
    let calls_before_roundtrip = port.retire_calls.load(Ordering::SeqCst);
    let personal_request = LocalFileListRequest { directory_ref: large.entry_ref.clone(), cursor: None, page_size: 64 };
    assert!(matches!(manager.list(&owner, &personal_request, 70_000_029), Err(FileError::Conflict)),
        "a true local prepare conflict is not swallowed or acknowledged as a completed proof");
    assert_eq!(fixture.connect_file().execute(
        "UPDATE yichen_local_files.effects SET request_digest=$3 WHERE actor_binding=$1 AND operation_id=$2 AND request_digest=$4 AND state='prepared' AND receipt_json IS NULL",
        &[&pending_actor, &pending_operation, &pending_digest, &wrong_digest]).unwrap(), 1);
    let _ = child(&manager, &owner, &large, "roundtrip-moved", 70_000_029);
    assert!(matches!(manager.enter_published_directory(&actor, &small_target.directory_anchor, 70_000_029), Err(FileError::Unavailable)),
        "shared qualification stays incomplete while owner physical list with shared facts succeeds");
    assert_eq!(port.retire_calls.load(Ordering::SeqCst), calls_before_roundtrip);
    fs::rename(fixture.files.join("large/roundtrip-moved"), fixture.files.join("small/roundtrip")).unwrap();
    let original_proof = fixture.connect_file().query_one(
        "SELECT e.actor_binding,e.operation_id,e.request_digest,e.state,q.sequence FROM yichen_local_files.effects e LEFT JOIN yichen_local_files.effect_queue q USING(actor_binding,operation_id) WHERE e.intent_json#>>'{directory_binding_retirement,expected,anchor_id}'=$1",
        &[&roundtrip_id]).unwrap();
    let proof_actor: String = original_proof.get(0); let proof_operation: String = original_proof.get(1);
    let proof_digest: String = original_proof.get(2);
    assert_eq!(original_proof.get::<_, String>(3), "prepared");
    assert!(original_proof.get::<_, Option<i64>>(4).is_none(), "owner observation prepares local facts but never enters FIFO");
    fixture.phase("durable-roundtrip-proof-before-stop");
    let sequence_before_restart: i64 = fixture.connect_file().query_one(
        "SELECT next_sequence FROM yichen_local_files.effect_sequence WHERE singleton=true", &[]).unwrap().get(0);
    let lifecycle = manager.native_lifecycle(); drop(manager);
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(10)));
    fixture.phase("first-native-owner-stopped");
    let restarted = Arc::new(LocalFileManager::new_with_worker(fixture.store(), port.clone(), fixture.binding(),
        FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").unwrap()))).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&restarted);
    let sequence_after_restart: i64 = fixture.connect_file().query_one(
        "SELECT next_sequence FROM yichen_local_files.effect_sequence WHERE singleton=true", &[]).unwrap().get(0);
    assert_eq!(sequence_after_restart, sequence_before_restart, "native owner recovery never resets the FIFO counter");
    assert_eq!(restarted.lookup_directory_binding(&owner, "bind.replacement").unwrap().unwrap(), replacement_binding,
        "restart keeps the original receipt and current registered sequence");
    let roundtrip_retired = restarted.lookup_directory_binding(&owner, "bind.roundtrip").unwrap().unwrap();
    assert_eq!(roundtrip_retired.effect, roundtrip_binding.effect);
    assert_eq!(roundtrip_retired.catalog_state, LocalFileDirectoryCatalogState::Retired);
    assert!(restarted.enter_published_directory(&actor, &roundtrip_target.directory_anchor, 70_000_030).is_err(),
        "a proved A-to-B-to-A change cannot revive the original grant after restart");
    port.block_reconciliation.store(true, Ordering::SeqCst);
    assert!(restarted.enter_published_directory(&actor, &small_target.directory_anchor, 70_000_031).is_err());
    assert_eq!(restarted.lookup_directory_binding(&owner, "bind.roundtrip").unwrap().unwrap(), roundtrip_retired,
        "failed retirement keeps the durable proof mask and original binding receipt");
    port.block_reconciliation.store(false, Ordering::SeqCst);
    let _ = restarted.enter_published_directory(&actor, &small_target.directory_anchor, 70_000_032).unwrap();
    let owner_root = restarted.enter_root(&owner, "root", 70_000_033).unwrap();
    let owner_small = child(&restarted, &owner, &owner_root, "small", 70_000_034);
    let current_roundtrip = child(&restarted, &owner, &owner_small, "roundtrip", 70_000_035);
    let new_parent = bind(&restarted, &owner, &current_roundtrip, "bind.roundtrip.new-parent", 70_000_036);
    let current_new_child = child(&restarted, &owner, &current_roundtrip, "new-child", 70_000_037);
    let new_child = bind(&restarted, &owner, &current_new_child, "bind.roundtrip.new-child", 70_000_038);
    let new_parent_target = new_parent.target.as_ref().unwrap(); let new_child_target = new_child.target.as_ref().unwrap();
    fixture.authorization.set_member_policy(policy(vec![rule("small", &small_target, all.clone(), vec![]),
        rule("large", &large_target, all.clone(), vec![]),
        rule("new.parent.deny", new_parent_target, vec![ServerFileAction::List], vec![ServerFileAction::Download]),
        rule("new.child.deny", new_child_target, vec![ServerFileAction::List], vec![ServerFileAction::Download])]), "grant.roundtrip.new.denies");
    let old_child_id = old_child_binding.target.as_ref().unwrap().directory_anchor.split(':').nth(1).unwrap();
    // Restore only this owned old metadata row to exercise recovery where the
    // parent CAS is now a newer loc; no production data or receipt is edited.
    fixture.connect_file().execute("UPDATE yichen_local_files.entity_anchors SET permission_retired_at=NULL WHERE anchor_id=$1",
        &[&old_child_id]).unwrap();
    let proof_receipts_before: Vec<(String, String, serde_json::Value)> = fixture.connect_file().query(
        "SELECT actor_binding,operation_id,receipt_json FROM yichen_local_files.effects WHERE request_digest=$1 ORDER BY actor_binding,operation_id", &[&proof_digest])
        .unwrap().into_iter().map(|row| (row.get(0), row.get(1), row.get(2))).collect();
    assert!(proof_receipts_before.iter().all(|row| row.0 == proof_actor), "member maintenance must keep the original local actor");
    fixture.phase("failed-flush-and-new-parent-child-denies");
    let lifecycle = restarted.native_lifecycle(); drop(restarted);
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(10)));
    let recovered = Arc::new(LocalFileManager::new_with_worker(fixture.store(), port.clone(), fixture.binding(),
        FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").unwrap()))).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&recovered);
    assert_eq!(recovered.lookup_directory_binding(&owner, "bind.roundtrip.new-parent").unwrap().unwrap(), new_parent);
    assert_eq!(recovered.lookup_directory_binding(&owner, "bind.roundtrip.new-child").unwrap().unwrap(), new_child,
        "old prefix proof cannot mask later registered child deny");
    let before_recovered_sequence: i64 = fixture.connect_file().query_one("SELECT next_sequence FROM yichen_local_files.effect_sequence WHERE singleton=true", &[]).unwrap().get(0);
    let _ = recovered.enter_published_directory(&actor, &new_parent_target.directory_anchor, 70_000_039).unwrap();
    let after_recovered_sequence: i64 = fixture.connect_file().query_one("SELECT next_sequence FROM yichen_local_files.effect_sequence WHERE singleton=true", &[]).unwrap().get(0);
    assert_eq!(after_recovered_sequence, before_recovered_sequence, "already Applied metadata recovery does not re-enter FIFO");
    let old_child_retired: Option<i64> = fixture.connect_file().query_one("SELECT permission_retired_at FROM yichen_local_files.entity_anchors WHERE anchor_id=$1",
        &[&old_child_id]).unwrap().get(0);
    assert!(old_child_retired.is_some(), "parent CAS mismatch still retires the independently covered old child");
    assert_eq!(recovered.lookup_directory_binding(&owner, "bind.roundtrip.new-parent").unwrap().unwrap(), new_parent);
    assert_eq!(recovered.lookup_directory_binding(&owner, "bind.roundtrip.new-child").unwrap().unwrap(), new_child);
    let proof_receipts_after: Vec<(String, String, serde_json::Value)> = fixture.connect_file().query(
        "SELECT actor_binding,operation_id,receipt_json FROM yichen_local_files.effects WHERE request_digest=$1 ORDER BY actor_binding,operation_id", &[&proof_digest])
        .unwrap().into_iter().map(|row| (row.get(0), row.get(1), row.get(2))).collect();
    assert_eq!(proof_receipts_after, proof_receipts_before, "idempotent restoration preserves every original actor/op/receipt");
    let remote_new_child = recovered.enter_published_directory(&actor, &new_child_target.directory_anchor, 70_000_040).unwrap();
    let new_file = child(&recovered, &actor, &remote_new_child, "new.bin", 70_000_041);
    assert!(matches!(recovered.transfer_source(&actor, &new_file.entry_ref, &new_file.revision,
        FileTransferLimits::default(), 70_000_042), Err(FileError::Denied)));
    let lifecycle = recovered.native_lifecycle(); drop(recovered);
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(10)));
    fixture.phase("durable-proof-idempotent-recovery-and-native-terminal");
    let evidence = serde_json::json!({"scope":"owned PG + actual A1 + normal protocol6 worker; no UI/SMB/cross-volume/recycle",
        "pending_original_effect":pending.effect,"confirmed_original_effect":confirmed.effect,"retired_original_effect":retired_view.effect,
        "rebound":rebound,"owner_discovery_lazy":true,"owner_list_retire_port_calls":0,"action_specific_ancestor_deny":true,
        "directory_parent_inheritance":true,"snapshot_unchanged":true,"old_refs_not_retargeted":true,
        "old_refs_keep_new_deny_binding":true,"missing_sequence_is_pending_not_retired":true,
        "roundtrip_proof_original_actor":proof_actor,"roundtrip_proof_original_operation":proof_operation,
        "roundtrip_restart_does_not_revive_grant":true,"failed_flush_keeps_mask":true,"parent_new_loc_old_child_retires":true,
        "shared_incomplete_existing_fact_keeps_personal_physical_list":true,
        "new_parent_and_child_deny_binding_unchanged":true,"applied_original_proof_recovery_no_fifo_or_receipt_rewrite":true});
    fs::write(fixture.root.join("directory-permission-results.json"), serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    println!("F4 raw evidence: {}", fixture.root.join("directory-permission-results.json").display());
}
