#![cfg(all(windows, feature = "read-diagnostics"))]

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
#[path = "support/sharing_views_windows.rs"]
mod sharing_views;
#[path = "support/file_windows_shortcuts_windows.rs"]
mod file_windows_shortcuts;
#[path = "support/parent_finish_windows.rs"]
mod parent_finish;
#[path = "support/directory_rename_windows.rs"]
mod directory_rename;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, sync::{Arc, Mutex, mpsc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_server::*;
use yichen_transfer::core::{CoreError, TransferSink, TransferSource};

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
fn map_error(error: ServerAuthorizedEffectError<FileError>) -> FileError {
    match error {
        ServerAuthorizedEffectError::Effect(error) => error,
        ServerAuthorizedEffectError::EffectUncertain => FileError::EffectUncertain,
        ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied) => FileError::Denied,
        ServerAuthorizedEffectError::Authorization(_) => FileError::Unavailable,
    }
}
struct PublicationAuthorization {
    current: Arc<authorization::RealAuthorization>,
    reject_projection: AtomicBool,
    lose_reply: AtomicBool,
    catalog_available: AtomicBool,
    blocked_projection_operation: Mutex<Option<String>>,
    ack_gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}
impl LocalFileAuthorizationPort for PublicationAuthorization {
    fn fenced_download_acceptance(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp, key: Option<&str>, accept: &mut dyn FnMut() -> Result<(), FileError>)
        -> Result<(), FileError> {
        self.current.fenced_download_acceptance(actor, target, stamp, key, accept)
    }
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> { self.current.authorize(actor, target, action) }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.current.action_snapshot(actor)
    }
    fn fenced_effect(&self, actor: &TrustedFileActor, checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.fenced_effect(actor, checks, effect)
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, _: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        self.current.action_snapshot(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        let receipt = self.current.store.with_published_roots_effect(&self.current.owner, 100, || {
            let receipt = effect()?;
            if self.blocked_projection_operation.lock().unwrap().as_deref() == Some(receipt.operation_id.as_str()) {
                return Err(FileError::EffectUncertain);
            }
            if self.reject_projection.swap(false, Ordering::SeqCst) { return Err(FileError::EffectUncertain); }
            let manager = self.current.manager.lock().unwrap().upgrade().ok_or(FileError::Unavailable)?;
            let roots = manager.root_authorization_projection_for_operation(actor, &receipt.operation_id)?.into_iter()
                .map(|root| ServerFileRootDefinition { root_id: root.root_id, security_generation: root.security_generation,
                    definition_version: root.definition_version, published: root.published, directory_anchors: root.directory_anchors }).collect();
            Ok((receipt, Some(ServerPublishedRootsUpdate::Complete(roots))))
        }).map_err(map_error)?;
        if self.lose_reply.swap(false, Ordering::SeqCst) {
            self.catalog_available.store(false, Ordering::SeqCst);
            return Err(FileError::EffectUncertain);
        }
        Ok(receipt)
    }
    fn fenced_directory_catalog(&self, actor: &TrustedFileActor,
        read: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        if !self.catalog_available.load(Ordering::SeqCst) { return Err(FileError::Unavailable); }
        self.current.action_snapshot(actor)?;
        let (authorized, identity) = match actor {
            TrustedFileActor::LocalOwner { .. } => (ServerAuthorizationActor::LocalOwner(self.current.owner.clone()), None),
            TrustedFileActor::ServerMember { workspace_id, session_id, member_id, device_id, .. } => (
                ServerAuthorizationActor::SharedMember(SharedMemberContext::from_authenticated_session(workspace_id.clone(), session_id.clone()).unwrap()),
                Some((member_id.as_str(), device_id.as_str())),
            ),
        };
        self.current.store.with_file_directory_catalog(&authorized, identity, 100, |roots| {
            let roots: Vec<_> = roots.iter().map(|root| LocalFileDirectoryCatalogRoot {
                root_id: root.root_id.clone(), security_generation: root.security_generation,
                definition_version: root.definition_version, directory_anchors: root.directory_anchors.clone(),
            }).collect(); read(&roots)
        }).map_err(map_error)
    }
    fn fenced_directory_publication_ack(&self, actor: &TrustedFileActor,
        ack: &mut dyn FnMut(&[LocalFileDirectoryCatalogRoot]) -> Result<(), FileError>) -> Result<(), FileError> {
        if !self.catalog_available.load(Ordering::SeqCst) { return Err(FileError::Unavailable); }
        self.current.action_snapshot(actor)?;
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        self.current.store.with_file_directory_publication_ack(&self.current.owner, 100, |roots| {
            let roots: Vec<_> = roots.iter().map(|root| LocalFileDirectoryCatalogRoot {
                root_id: root.root_id.clone(), security_generation: root.security_generation,
                definition_version: root.definition_version, directory_anchors: root.directory_anchors.clone(),
            }).collect();
            if let Some((entered, release)) = self.ack_gate.lock().unwrap().take() {
                entered.send(()).map_err(|_| FileError::Unavailable)?;
                release.recv_timeout(Duration::from_secs(5)).map_err(|_| FileError::Unavailable)?;
            }
            ack(&roots)
        }).map_err(map_error)
    }
}
fn owner_child(manager: &LocalFileManager, owner: &TrustedFileActor, name: &str, now: u64) -> LocalFileEntryView {
    let root = manager.enter_root(owner, "root", now).unwrap();
    manager.list(owner, &LocalFileListRequest { directory_ref: root.entry_ref, cursor: None, page_size: 128 }, now + 1).unwrap()
        .entries.into_iter().find(|entry| entry.display_name == name).unwrap()
}
fn request(operation: &str, entry: &LocalFileEntryView) -> LocalFilePublishDirectoryRequest {
    LocalFilePublishDirectoryRequest { operation_id: operation.into(), directory_ref: entry.entry_ref.clone(),
        expected_revision: entry.revision.clone(), display_name: format!("Published {}", entry.display_name) }
}
fn rule(id: &str, target: &LocalFileDirectoryTarget, allow: Vec<ServerFileAction>, deny: Vec<ServerFileAction>) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
        directory_anchor: target.directory_anchor.clone(), include_descendants: true, definition_version: target.definition_version, allow, deny }
}
fn snapshot(target: &LocalFileDirectoryTarget) -> ServerAuthorizationSnapshot {
    ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![rule("child", target,
        vec![ServerFileAction::List, ServerFileAction::ReadPreview, ServerFileAction::Download, ServerFileAction::CreateFile], vec![])] }
}
fn held_sink(manager: &Arc<LocalFileManager>, actor: &TrustedFileActor, parent: &LocalFileEntryView,
    source: &TransferObjectRef, operation: &str, now: u64) -> (LocalFileTransferSink, UnifiedTransferDescriptor) {
    let mut sink = manager.prepare_transfer_sink(actor, &parent.entry_ref, &format!("{operation}.bin"), None,
        operation, 8, FileTransferLimits::default(), now).unwrap();
    let source_id = match actor {
        TrustedFileActor::LocalOwner { personal_workspace_id, .. } => personal_workspace_id,
        TrustedFileActor::ServerMember { workspace_id, .. } => workspace_id,
    };
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity { protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION, source_id: source_id.clone(),
            transfer_id: operation.into(), idempotency_key: operation.into() },
        direction: TransferDirection::Upload, source: source.clone(), sink: sink.sink_object().clone(),
        total_bytes: 8, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha(b"abcdefgh")),
    };
    descriptor.validate().unwrap();
    sink.bind_descriptor(&descriptor).unwrap();
    let staging = sink.staging_id().to_owned();
    sink.write_chunk(&descriptor, &staging, 0, b"abcd").unwrap();
    (sink, descriptor)
}
fn projection(manager: &LocalFileManager, owner: &TrustedFileActor) -> Vec<ServerFileRootDefinition> {
    manager.root_authorization_projection(owner).unwrap().into_iter().map(|root| ServerFileRootDefinition {
        root_id: root.root_id, security_generation: root.security_generation, definition_version: root.definition_version,
        published: root.published, directory_anchors: root.directory_anchors,
    }).collect()
}
fn fields(page: &LocalFileListPage) -> serde_json::Value {
    serde_json::to_value(page.entries.iter().map(|entry| (&entry.display_name, entry.kind, &entry.revision, entry.byte_length, &entry.allowed_actions)).collect::<Vec<_>>()).unwrap()
}
fn samples(manager: &LocalFileManager, actor: &TrustedFileActor, target: &LocalFileDirectoryTarget, label: &str) -> serde_json::Value {
    samples_with_source_queries(manager, actor, target, label, 1)
}
fn samples_with_source_queries(manager: &LocalFileManager, actor: &TrustedFileActor,
    target: &LocalFileDirectoryTarget, label: &str, expected_source_queries: u64) -> serde_json::Value {
    let view = manager.enter_published_directory(actor, &target.directory_anchor, 40_000_000).unwrap();
    let request = LocalFileListRequest { directory_ref: view.entry_ref, cursor: None, page_size: 128 };
    manager.list(actor, &request, 40_000_001).unwrap();
    let mut timings = Vec::new(); let mut reference = None; let mut observations = Vec::new();
    for index in 0..20 {
        let start = Instant::now();
        let (page, count) = observe_local_file_reads(|| manager.list(actor, &request, 40_000_002 + index));
        let page = page.unwrap(); timings.push(start.elapsed().as_micros());
        let current = fields(&page);
        if let Some(previous) = &reference { assert_eq!(previous, &current); } else { reference = Some(current); }
        observations.push(serde_json::json!({"facts_queries":count.directory_fact_queries,"source_queries":count.directory_source_queries,"root_queries":count.root_catalog_queries,
            "private_queries":count.private_reservation_queries,"issued":count.entry_leases_issued,"expiry_sweeps":count.entry_expiry_sweeps}));
        assert_eq!(count.entry_expiry_sweeps, 1);
        assert!(count.directory_fact_queries <= 6, "batch key queries, not per metadata item/ancestor");
        assert_eq!(count.directory_source_queries, expected_source_queries,
            "one derived child-publication query for private roots; none for an explicit published whole root");
    }
    serde_json::json!({"backend":label,"warm_samples":20,"list_page_size":128,"fields":reference,"list_us":timings,"observations":observations})
}

#[test]
#[ignore = "one small owned PG/normal worker fixture; original metadata recovery, no fault kill/SMB"]
fn whole_root_original_publication_recovery_preserves_children_and_write_only_actions() {
    let fixture = fixture::Fixture::for_root_publication();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let authorization = Arc::new(PublicationAuthorization { current: fixture.authorization.clone(),
        reject_projection: AtomicBool::new(false), lose_reply: AtomicBool::new(false), catalog_available: AtomicBool::new(true),
        blocked_projection_operation: Mutex::new(None), ack_gate: Mutex::new(None) });
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal protocol3 worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let mut connected = fixture.connected(); connected.label = fixture.files.display().to_string();
    let original = manager.configure_root(&owner, "root.bind", "root", &connected, false, None, false).unwrap();
    manager.configure_private_control(&owner, "root.private", "root").unwrap();
    let owner_root = manager.enter_root(&owner, "root", 60_000_000).unwrap();
    let child = owner_child(&manager, &owner, "small", 60_000_001);
    let child_receipt = manager.publish_directory(&owner, &request("child.confirmed", &child), 60_000_002).unwrap();
    let child_target = child_receipt.target.unwrap();
    let entries_request = LocalFilePublishedEntriesRequest { after: None, page_size: 64 };
    assert!(manager.published_entries(&actor, &entries_request).unwrap().entries.is_empty(), "published is not a grant");
    fixture.authorization.set_member_policy(snapshot(&child_target), "allow.child");
    let remote_child = manager.enter_published_entry(&actor, &LocalFilePublishedEntrySelector::Directory {
        directory_anchor: child_target.directory_anchor.clone() }, 60_000_003).unwrap();
    let remote_page = manager.list(&actor, &LocalFileListRequest { directory_ref: remote_child.entry_ref.clone(), cursor: None, page_size: 64 }, 60_000_004).unwrap();
    let remote_file = remote_page.entries.iter().find(|entry| entry.display_name == "file-0000.bin").unwrap();
    let mut remote_source = manager.transfer_source(&actor, &remote_file.entry_ref, &remote_file.revision, FileTransferLimits::default(), 60_000_005).unwrap();
    let remote_object = remote_source.describe().unwrap().object;
    let (mut remote_sink, remote_descriptor) = held_sink(&manager, &actor, &remote_child, &remote_object, "remote-held", 60_000_005);
    let owner_page = manager.list(&owner, &LocalFileListRequest { directory_ref: child.entry_ref.clone(), cursor: None, page_size: 64 }, 60_000_006).unwrap();
    let owner_file = owner_page.entries.iter().find(|entry| entry.display_name == "file-0000.bin").unwrap();
    let mut owner_source = manager.transfer_source(&owner, &owner_file.entry_ref, &owner_file.revision, FileTransferLimits::default(), 60_000_006).unwrap();
    let owner_object = owner_source.describe().unwrap().object;
    let (mut owner_sink, owner_descriptor) = held_sink(&manager, &owner, &child, &owner_object, "owner-held", 60_000_006);

    let publish = LocalFilePublishRootRequest { operation_id: "root.publish".into(), root_id: "root".into(),
        expected_generation: original.security_generation, shared_display_name: "Whole public root".into() };
    *authorization.blocked_projection_operation.lock().unwrap() = Some(publish.operation_id.clone());
    let pending = manager.publish_root(&owner, &publish).unwrap();
    assert_eq!(pending.effect.state, LocalFileEffectState::Applied);
    assert_eq!(pending.catalog_state, LocalFileDirectoryCatalogState::Pending);
    assert!(pending.target.is_none());
    let pending_request = LocalFilePendingPublicationsRequest { after: None, page_size: 1 };
    let pending_roots = manager.pending_publications(&owner, &pending_request).unwrap();
    assert_eq!(pending_roots.pending.len(), 1); assert!(pending_roots.next_after.is_none());
    assert_eq!(pending_roots.pending[0].kind, LocalFilePublicationKind::Root);
    assert_eq!(pending_roots.pending[0].display_name, "Whole public root");
    assert_eq!(pending_roots.pending[0].effect_state, LocalFileEffectState::Applied);
    assert_eq!(pending_roots.pending[0].availability, LocalFileAvailability::Unchecked);
    assert_eq!(manager.pending_publications(&actor, &pending_request), Err(FileError::Denied));
    let projected = manager.root_authorization_projection(&owner).unwrap();
    assert!(!projected[0].directory_anchors.contains(&projected[0].root_anchor));
    assert!(projected[0].directory_anchors.contains(&child_target.directory_anchor));
    assert_eq!(projected[0].security_generation, original.security_generation);
    assert_eq!(projected[0].definition_version, original.definition_version);
    let next = owner_child(&manager, &owner, "large", 60_000_007);
    let next_receipt = manager.publish_directory(&owner, &request("other.child", &next), 60_000_008).unwrap();
    assert_eq!(next_receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert_eq!(manager.lookup_root_publication(&owner, &publish.operation_id).unwrap().unwrap().catalog_state,
        LocalFileDirectoryCatalogState::Pending, "another Complete cannot absorb this pending root");
    assert_eq!(remote_source.read_chunk(&remote_object, 0, 4).unwrap(), b"ssss");
    assert_eq!(owner_source.read_chunk(&owner_object, 0, 4).unwrap(), b"ssss");
    let remote_staging = remote_sink.staging_id().to_owned(); let owner_staging = owner_sink.staging_id().to_owned();
    remote_sink.write_chunk(&remote_descriptor, &remote_staging, 4, b"efgh").unwrap();
    owner_sink.write_chunk(&owner_descriptor, &owner_staging, 4, b"efgh").unwrap();
    assert!(manager.list(&owner, &LocalFileListRequest { directory_ref: owner_root.entry_ref.clone(), cursor: None, page_size: 64 }, 60_000_009).is_ok());
    let (bookmarks, observed) = observe_local_file_reads(|| manager.published_entries(&actor, &entries_request));
    assert_eq!(bookmarks.unwrap().entries.len(), 1, "only the independently authorized confirmed child");
    assert_eq!(observed.entry_leases_issued, 0);
    assert!(observed.directory_fact_queries <= 1, "request batch, not one query per candidate/ancestor");

    *authorization.blocked_projection_operation.lock().unwrap() = None;
    // A reconstructed owner view obtains the original ID from persisted metadata,
    // rather than requiring the vanished window's publication request/ref.
    let recovered = manager.lookup_root_publication(&owner, &pending_roots.pending[0].operation_id).unwrap().unwrap();
    assert_eq!(recovered.effect, pending.effect, "same original receipt and FIFO sequence, no new effect");
    assert_eq!(recovered.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let root_target = recovered.target.clone().unwrap();
    assert_ne!(root_target.directory_anchor, identity_anchor(original.identity));
    assert_eq!(root_target.root_security_generation, child_target.root_security_generation);
    assert_eq!(manager.lookup_root_publication(&owner, &publish.operation_id).unwrap().unwrap(), recovered);
    assert_eq!(manager.publish_root(&owner, &publish).unwrap(), recovered);
    assert!(manager.pending_publications(&owner, &pending_request).unwrap().pending.is_empty());
    assert_eq!(remote_source.read_chunk(&remote_object, 4, 4).unwrap(), b"ssss");
    assert_eq!(owner_source.read_chunk(&owner_object, 4, 4).unwrap(), b"ssss");
    assert_eq!(remote_sink.read_chunk(&remote_descriptor, &remote_staging, 0, 8).unwrap(), b"abcdefgh");
    assert_eq!(owner_sink.read_chunk(&owner_descriptor, &owner_staging, 0, 8).unwrap(), b"abcdefgh");
    drop(remote_sink); drop(owner_sink); drop(remote_source); drop(owner_source);

    let deep = owner_child(&manager, &owner, "deep", 60_000_010);
    let deep_request = request("child.rollback", &deep);
    *authorization.blocked_projection_operation.lock().unwrap() = Some(deep_request.operation_id.clone());
    let child_pending = manager.publish_directory(&owner, &deep_request, 60_000_011).unwrap();
    assert_eq!(child_pending.catalog_state, LocalFileDirectoryCatalogState::Pending);
    let pending_children = manager.pending_publications(&owner, &pending_request).unwrap();
    assert_eq!(pending_children.pending.len(), 1);
    assert_eq!(pending_children.pending[0].kind, LocalFilePublicationKind::Directory);
    assert_eq!(pending_children.pending[0].display_name, deep_request.display_name);
    assert_eq!(pending_children.pending[0].effect_state, LocalFileEffectState::Applied);
    *authorization.blocked_projection_operation.lock().unwrap() = None;
    drop(deep_request);
    let child_recovered = manager.lookup_directory_publication(&owner, &pending_children.pending[0].operation_id).unwrap().unwrap();
    assert_eq!(child_recovered.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert_eq!(child_recovered.effect, child_pending.effect, "child also uses formal original-id recovery, not test Complete");
    assert!(manager.pending_publications(&owner, &pending_request).unwrap().pending.is_empty());

    let mut write_only = ServerAuthorizationSnapshot::default();
    write_only.file_rules = vec![rule("root.create", &root_target, vec![ServerFileAction::CreateFile], vec![]),
        rule("child.create", &child_target, vec![ServerFileAction::CreateFile], vec![])];
    fixture.authorization.set_member_policy(write_only, "write.only");
    assert_eq!(manager.published_directory_targets(&actor, &LocalFileDirectoryTargetsRequest { after: None, page_size: 64 }), Err(FileError::Denied));
    assert_eq!(manager.publish_root(&actor, &publish), Err(FileError::Denied));
    assert_eq!(manager.known_root_views(&actor), Err(FileError::Denied));
    let visible = manager.published_entries(&actor, &LocalFilePublishedEntriesRequest { after: None, page_size: 1 }).unwrap();
    assert_eq!(visible.entries.len(), 1); assert!(visible.next_after.is_some());
    let mut all = visible.entries; let mut after = visible.next_after;
    while let Some(cursor) = after {
        let page = manager.published_entries(&actor, &LocalFilePublishedEntriesRequest { after: Some(cursor), page_size: 1 }).unwrap();
        assert_eq!(page.entries.len(), 1); all.extend(page.entries); after = page.next_after;
    }
    assert_eq!(all.len(), 4, "root descendant permission can discover the three confirmed children");
    assert!(all.iter().all(|entry| entry.availability == LocalFileAvailability::Unchecked));
    assert_eq!(all.iter().find(|entry| matches!(entry.selector, LocalFilePublishedEntrySelector::Root { .. })).unwrap().display_name,
        "Whole public root");
    let root_selector = LocalFilePublishedEntrySelector::Root { root_id: "root".into(), security_generation: original.security_generation };
    let root_ref = manager.enter_published_entry(&actor, &root_selector, 60_000_012).unwrap();
    let child_ref = manager.enter_published_entry(&actor, &LocalFilePublishedEntrySelector::Directory { directory_anchor: child_target.directory_anchor.clone() }, 60_000_013).unwrap();
    for (name, entry) in [("write-root.bin", &root_ref), ("write-child.bin", &child_ref)] {
        assert_eq!(entry.allowed_actions, vec![ServerFileAction::CreateFile]);
        assert_eq!(manager.list(&actor, &LocalFileListRequest { directory_ref: entry.entry_ref.clone(), cursor: None, page_size: 64 }, 60_000_014), Err(FileError::Denied));
        let receipt = manager.mutate(&actor, &LocalFileMutationRequest { operation_id: name.into(), mutation: LocalFileMutation::CreateFile {
            parent_ref: entry.entry_ref.clone(), name: name.into() } }, 60_000_015).unwrap();
        assert_eq!(receipt.state, LocalFileEffectState::Applied);
        let created = receipt.entry.unwrap();
        assert_eq!(manager.read_preview(&actor, &created.entry_ref, &created.revision, 4, 60_000_016), Err(FileError::Denied));
    }
    assert!(fixture.files.join("write-root.bin").is_file()); assert!(fixture.files.join("small/write-child.bin").is_file());
    let renamed = manager.publish_root(&owner, &LocalFilePublishRootRequest { operation_id: "root.rename".into(),
        shared_display_name: "Renamed public root".into(), ..publish.clone() }).unwrap();
    assert_eq!(renamed.target.as_ref().unwrap().directory_anchor, root_target.directory_anchor);
    assert_eq!(renamed.target.as_ref().unwrap().definition_version, root_target.definition_version);
    assert_eq!(manager.enter_published_entry(&actor, &root_selector, 60_000_017).unwrap().display_name, "Renamed public root");
    assert_eq!(manager.lookup_root_publication(&owner, &publish.operation_id).unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let mut manager_policy = ServerAuthorizationSnapshot::default();
    manager_policy.grants.push(ServerPermissionGrant { permission_id: SERVER_AUTHORIZATION_MODIFY.into(), definition_version: 1, security_epoch: 1 });
    fixture.authorization.set_member_policy(manager_policy, "manager.metadata.only");
    assert!(manager.published_entries(&actor, &entries_request).unwrap().entries.is_empty(), "management metadata is not browse permission");
    assert_eq!(manager.pending_publications(&actor, &pending_request), Err(FileError::Denied), "permission-edit is not owner recovery");
    assert_eq!(manager.published_directory_targets(&actor, &LocalFileDirectoryTargetsRequest { after: None, page_size: 64 }), Err(FileError::Denied), "directory editing is native-owner-only, not permission.modify");
    let targets = manager.published_directory_targets(&owner, &LocalFileDirectoryTargetsRequest { after: None, page_size: 64 }).unwrap();
    assert_eq!(targets.targets.len(), 4);
    assert_eq!(targets.targets.iter().find(|target| target.directory_anchor == root_target.directory_anchor).unwrap().display_name, "Renamed public root");
    assert!(targets.targets.iter().all(|target| target.display_name != connected.label));
    let unchanged = manager.configure_root(&owner, "root.unchanged", "root", &connected, true, Some(original.security_generation), false).unwrap();
    assert_eq!(unchanged.publication_epoch, 1); assert_eq!(unchanged.security_generation, original.security_generation);
    assert_eq!(unchanged.shared_display_name.as_deref(), Some("Renamed public root"));
    let withdrawn = manager.configure_root(&owner, "root.withdraw", "root", &connected, false, Some(original.security_generation), false).unwrap();
    assert!(withdrawn.security_generation > original.security_generation);
    assert_eq!(manager.list(&actor, &LocalFileListRequest { directory_ref: root_ref.entry_ref, cursor: None, page_size: 1 }, 60_000_018), Err(FileError::StaleReference));
    assert_eq!(manager.list(&owner, &LocalFileListRequest { directory_ref: owner_root.entry_ref, cursor: None, page_size: 1 }, 60_000_019), Err(FileError::StaleReference));
    assert_eq!(manager.lookup_root_publication(&owner, &publish.operation_id).unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Pending);
    let republished = manager.publish_root(&owner, &LocalFilePublishRootRequest { operation_id: "root.republish".into(),
        expected_generation: withdrawn.security_generation, ..publish.clone() }).unwrap();
    assert_ne!(republished.target.as_ref().unwrap().directory_anchor, root_target.directory_anchor);
    assert!(manager.published_entries(&actor, &entries_request).unwrap().entries.is_empty(), "old generations/epochs never inherit new grants");
    let mut sql = fixture.connect_file();
    let publication_effects: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.effects WHERE operation_id IN ('root.publish','child.rollback')", &[]).unwrap().get(0);
    assert_eq!(publication_effects, 2);
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5))); assert!(lifecycle.actual_exit());
    fs::write(fixture.root.join("root-publication-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "scope":"production native worker + real A1/PG composition, no Desktop/signed wire/UI/SMB",
        "root_file_applied_a1_rollback":pending,"root_original_lookup_recovery":recovered,
        "child_file_applied_a1_rollback":child_pending,"child_original_lookup_recovery":child_recovered,
        "owner_persisted_pending_root_ids":pending_roots,"owner_persisted_pending_child_ids":pending_children,
        "original_effect_rows":publication_effects,"root_generation_preserved":true,"independent_child_held_bytes_preserved":true,
        "owner_refs_and_held_bytes_preserved":true,"root_and_child_create_only_no_list_or_read":true,
        "metadata_issue_refs":observed.entry_leases_issued,"metadata_batch_facts":observed.directory_fact_queries,
        "root_rename_no_generation_or_epoch_change":true,"old_configure_withdrawal_preserved":true,
        "new_publication_does_not_reuse_old_anchor":true,"normal_actual_exit":lifecycle.actual_exit()
    })).unwrap()).unwrap();
    println!("F16 root publication raw evidence: {}", fixture.root.join("root-publication-results.json").display());
}

#[test]
#[ignore = "one isolated actual A1/PG and normal native worker; only owned .validation files, no fault kill/SMB"]
fn directory_publication_current_catalog_actor_refs_and_original_receipt_recovery() {
    let fixture = fixture::Fixture::for_directory_publication();
    fs::write(fixture.files.join("small/child-0000/stamp.bin"), [b'r'; 32]).unwrap();
    let owner = local_actor(&fixture.authorization); let actor = member(&fixture.authorization);
    let authorization = Arc::new(PublicationAuthorization { current: fixture.authorization.clone(),
        reject_projection: AtomicBool::new(false), lose_reply: AtomicBool::new(false), catalog_available: AtomicBool::new(true),
        blocked_projection_operation: Mutex::new(None),
        ack_gate: Mutex::new(None) });
    let store = fixture.store();
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("normal prebuilt protocol3 worker"));
    assert!(executable.is_absolute() && executable.is_file());
    let manager = Arc::new(LocalFileManager::new_with_worker(store.clone(), authorization.clone(), fixture.binding(), FileWorkerConfig::new(executable)).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    manager.configure_root(&owner, "root.configure", "root", &fixture.connected(), false, None, false).unwrap();
    manager.configure_private_control(&owner, "private.configure", "root").unwrap();
    let small = owner_child(&manager, &owner, "small", 30_000_000);
    let owner_page = manager.list(&owner, &LocalFileListRequest { directory_ref: small.entry_ref.clone(), cursor: None, page_size: 128 }, 30_000_001).unwrap();
    let owner_file = owner_page.entries.iter().find(|entry| entry.display_name == "file-0000.bin").unwrap();
    let mut owner_source = manager.transfer_source(&owner, &owner_file.entry_ref, &owner_file.revision, FileTransferLimits::default(), 30_000_001).unwrap();
    let owner_object = owner_source.describe().unwrap().object;
    let (mut owner_sink, owner_descriptor) = held_sink(&manager, &owner, &small, &owner_object, "owner-held", 30_000_001);
    let publish = request("small.publish", &small);
    let receipt = manager.publish_directory(&owner, &publish, 30_000_002).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let target = receipt.target.clone().unwrap();
    assert_eq!(manager.publish_directory(&owner, &publish, 30_300_010).unwrap(), receipt, "same original op survives expired ref without replay");
    assert!(manager.list(&owner, &LocalFileListRequest { directory_ref: small.entry_ref.clone(), cursor: None, page_size: 32 }, 30_000_004).is_ok());
    assert_eq!(owner_source.read_chunk(&owner_object, 0, 4).unwrap(), b"ssss");
    let owner_staging = owner_sink.staging_id().to_owned();
    owner_sink.write_chunk(&owner_descriptor, &owner_staging, 4, b"efgh").unwrap();
    assert_eq!(manager.publish_directory(&actor, &publish, 30_000_005), Err(FileError::Denied));
    let page_request = LocalFileDirectoryTargetsRequest { after: None, page_size: 1 };
    assert_eq!(manager.published_directory_targets(&actor, &page_request), Err(FileError::Denied));
    let owner_targets = manager.published_directory_targets(&owner, &page_request).unwrap();
    assert_eq!(owner_targets.targets, vec![target.clone()]);
    assert!(owner_targets.next_after.is_none(), "the one confirmed child exhausts this catalog");
    let root_targets = manager.published_directory_targets(&owner, &LocalFileDirectoryTargetsRequest { after: None, page_size: 128 }).unwrap();
    assert_eq!(root_targets.targets, vec![target.clone()], "a privately bound root is never an assignable parent");
    assert!(root_targets.next_after.is_none());
    let private_projection = manager.root_authorization_projection(&owner).unwrap();
    let bound_root = &private_projection[0];
    assert!(bound_root.published, "confirmed child makes its source available");
    assert!(!bound_root.directory_anchors.contains(&bound_root.root_anchor));
    let unchanged = manager.configure_root(&owner, "root.still-private", "root", &fixture.connected(), false,
        Some(bound_root.security_generation), false).unwrap();
    assert_eq!(unchanged.security_generation, bound_root.security_generation);
    assert_eq!(manager.lookup_directory_publication(&owner, "small.publish").unwrap().unwrap().catalog_state,
        LocalFileDirectoryCatalogState::Confirmed, "false to false is not withdrawal of independently published children");
    fixture.authorization.set_member_policy(snapshot(&target), "child.allow");
    assert_eq!(manager.enter_root(&actor, "root", 30_000_006), Err(FileError::Denied), "child-only grant gives no physical parent List");
    let child = manager.enter_published_directory(&actor, &target.directory_anchor, 30_000_007).unwrap();
    assert_ne!(child.entry_ref, small.entry_ref);
    assert_eq!(manager.list(&actor, &LocalFileListRequest { directory_ref: small.entry_ref.clone(), cursor: None, page_size: 32 }, 30_000_008), Err(FileError::Denied));
    let page = manager.list(&actor, &LocalFileListRequest { directory_ref: child.entry_ref.clone(), cursor: None, page_size: 128 }, 30_000_009).unwrap();
    let file = page.entries.iter().find(|entry| entry.display_name == "file-0000.bin").unwrap();
    assert_eq!(manager.read_preview(&actor, &file.entry_ref, &file.revision, 32, 30_000_010).unwrap(), vec![b's'; 32]);
    let applied = manager.mutate(&actor, &LocalFileMutationRequest { operation_id: "child.create".into(),
        mutation: LocalFileMutation::CreateFile { parent_ref: child.entry_ref.clone(), name: "member-created.bin".into() } }, 30_000_011).unwrap();
    assert!(applied.accepted_sequence > receipt.effect.accepted_sequence);

    // Remote capabilities are publication leases; the native owner's are not.
    let old_nested = page.entries.iter().find(|entry| entry.display_name == "child-0000").unwrap();
    let nested_page = manager.list(&actor, &LocalFileListRequest { directory_ref: old_nested.entry_ref.clone(), cursor: None, page_size: 32 }, 30_000_012).unwrap();
    let nested_file = &nested_page.entries[0];
    let mut remote_source = manager.transfer_source(&actor, &nested_file.entry_ref, &nested_file.revision, FileTransferLimits::default(), 30_000_013).unwrap();
    let remote_object = remote_source.describe().unwrap().object;
    let (mut remote_sink, remote_descriptor) = held_sink(&manager, &actor, old_nested, &remote_object, "remote-held", 30_000_013);
    let nested_owner = manager.list(&owner, &LocalFileListRequest { directory_ref: small.entry_ref.clone(), cursor: None, page_size: 128 }, 30_000_014).unwrap()
        .entries.into_iter().find(|entry| entry.display_name == "child-0000").unwrap();
    let nested = manager.publish_directory(&owner, &request("nested.publish", &nested_owner), 30_000_015).unwrap();
    assert_eq!(nested.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert!(manager.list(&owner, &LocalFileListRequest { directory_ref: nested_owner.entry_ref, cursor: None, page_size: 32 }, 30_000_016).is_ok());
    assert_eq!(owner_source.read_chunk(&owner_object, 4, 4).unwrap(), b"ssss");
    assert_eq!(manager.list(&actor, &LocalFileListRequest { directory_ref: old_nested.entry_ref.clone(), cursor: None, page_size: 32 }, 30_000_016), Err(FileError::StaleReference));
    assert_eq!(remote_source.read_chunk(&remote_object, 4, 4), Err(CoreError::Conflict));
    let remote_staging = remote_sink.staging_id().to_owned();
    assert_eq!(remote_sink.write_chunk(&remote_descriptor, &remote_staging, 4, b"efgh"), Err(CoreError::Conflict));
    drop(remote_sink); drop(remote_source); drop(owner_sink); drop(owner_source);

    let owner_context = ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone());
    let group = fixture.authorization.store.write(&owner_context, &ServerAuthorizationWriteRequest { operation_id: "child.group".into(), trace_id: "f16".into(),
        mutation: ServerAuthorizationMutation::CreateGroup { group_id: "child_group".into(), display_name: "Child group".into(), template: snapshot(&target) } }, 100).unwrap();
    assert_eq!(group.group.unwrap().template, snapshot(&target));
    let mut invalid = snapshot(&target); invalid.file_rules[0].directory_anchor = format!("dir:{}:0000000000000001", "a".repeat(64));
    assert!(matches!(fixture.authorization.store.write(&owner_context, &ServerAuthorizationWriteRequest { operation_id: "invalid.group".into(), trace_id: "f16".into(),
        mutation: ServerAuthorizationMutation::CreateGroup { group_id: "invalid_group".into(), display_name: "Invalid".into(), template: invalid } }, 100), Err(ServerAuthorizationError::Denied)));
    let mut fake_root = snapshot(&target); fake_root.file_rules[0].directory_anchor = bound_root.root_anchor.clone();
    assert!(matches!(fixture.authorization.store.write(&owner_context, &ServerAuthorizationWriteRequest { operation_id: "private-root.group".into(), trace_id: "f16".into(),
        mutation: ServerAuthorizationMutation::CreateGroup { group_id: "private_root".into(), display_name: "Private root".into(), template: fake_root.clone() } }, 100), Err(ServerAuthorizationError::Denied)));
    let shared_context = SharedMemberContext::from_authenticated_session(fixture.authorization.workspace.clone(), "4".repeat(32)).unwrap();
    let (mut old_snapshot, catalog) = fixture.authorization.store.file_authorization_snapshot(&shared_context,
        &fixture.authorization.member, &fixture.authorization.device, 100).unwrap();
    old_snapshot.snapshot.file_rules.extend(fake_root.file_rules.clone());
    let root_target = ServerFileAuthorizationTarget { root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
        definition_version: target.definition_version, directory_anchor: bound_root.root_anchor.clone(), ancestor_anchors: Default::default() };
    assert!(!catalog.permits_file(&old_snapshot.snapshot, &root_target, ServerFileAction::List), "custom stale snapshot cannot revive an unpublic parent");
    let sibling_target = ServerFileAuthorizationTarget { directory_anchor: "unpublished-sibling".into(), ancestor_anchors: [bound_root.root_anchor.clone()].into(), ..root_target.clone() };
    assert!(!catalog.permits_file(&old_snapshot.snapshot, &sibling_target, ServerFileAction::List));

    let large = owner_child(&manager, &owner, "large", 30_000_020);
    *authorization.blocked_projection_operation.lock().unwrap() = Some("large.pending".into());
    authorization.reject_projection.store(true, Ordering::SeqCst);
    let pending = manager.publish_directory(&owner, &request("large.pending", &large), 30_000_022).unwrap();
    assert_eq!(pending.effect.state, LocalFileEffectState::Applied); assert_eq!(pending.catalog_state, LocalFileDirectoryCatalogState::Pending); assert!(pending.target.is_none());
    assert_eq!(manager.lookup_directory_publication(&owner, "large.pending").unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Pending);
    let deep = owner_child(&manager, &owner, "deep", 30_000_030);
    authorization.lose_reply.store(true, Ordering::SeqCst);
    let deep_request = request("deep.lost-ack", &deep);
    let lost = manager.publish_directory(&owner, &deep_request, 30_000_032).unwrap();
    assert_eq!(lost.effect.state, LocalFileEffectState::Applied); assert_eq!(lost.catalog_state, LocalFileDirectoryCatalogState::Pending);
    authorization.catalog_available.store(true, Ordering::SeqCst);
    let (entered_tx, entered_rx) = mpsc::channel(); let (release_tx, release_rx) = mpsc::channel();
    *authorization.ack_gate.lock().unwrap() = Some((entered_tx, release_rx));
    let ack_manager = manager.clone(); let ack_owner = owner.clone();
    let ack = std::thread::spawn(move || ack_manager.lookup_directory_publication(&ack_owner, "deep.lost-ack").unwrap().unwrap());
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let roots_without_pending = projection(&manager, &owner);
    let mut competing_client = fixture.connect_a1();
    let competing_pid: i32 = competing_client.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    let competing_store = PostgresServerAuthorizationStore::new(competing_client, ServerAuthorizationCatalog::new(vec![], vec![]).unwrap());
    let competing_owner = fixture.authorization.owner.clone();
    let (changed_tx, changed_rx) = mpsc::channel();
    let complete = std::thread::spawn(move || {
        competing_store.with_published_roots_effect(&competing_owner, 100, || Ok::<_, FileError>(((), Some(ServerPublishedRootsUpdate::Complete(roots_without_pending))))).unwrap();
        changed_tx.send(()).unwrap();
    });
    let mut inspector = fixture.connect_a1(); let wait_started = Instant::now();
    while !inspector.query_one("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE pid=$1 AND locktype IN ('transactionid','tuple') AND NOT granted)", &[&competing_pid]).unwrap().get::<_, bool>(0) {
        assert!(wait_started.elapsed() < Duration::from_secs(3), "independent Complete must wait on the actual A1 S fence");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(changed_rx.try_recv().is_err());
    release_tx.send(()).unwrap();
    let recovered = ack.join().unwrap(); complete.join().unwrap(); changed_rx.recv().unwrap();
    assert_eq!(recovered.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert_eq!(manager.lookup_directory_publication(&owner, "deep.lost-ack").unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Pending,
        "a later Complete change is re-read, never a fence-external cached confirmation");
    fixture.authorization.store.with_published_roots_effect(&fixture.authorization.owner, 100,
        || Ok::<_, FileError>(((), Some(ServerPublishedRootsUpdate::Complete(projection(&manager, &owner)))))).unwrap();
    assert_eq!(manager.publish_directory(&owner, &deep_request, 31_000_000).unwrap(), recovered);
    assert_eq!(manager.lookup_directory_publication(&owner, "large.pending").unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Pending, "unrelated Complete refresh cannot republish another pending op");
    let mut sql = fixture.connect_file();
    let counts = sql.query_one("SELECT count(*),count(*) FILTER(WHERE pending_catalog_actor IS NOT NULL) FROM yichen_local_files.entity_anchors", &[]).unwrap();
    assert_eq!(counts.get::<_, i64>(0), 4); assert_eq!(counts.get::<_, i64>(1), 1);
    let effects: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.effects WHERE operation_id IN ('small.publish','nested.publish','large.pending','deep.lost-ack')", &[]).unwrap().get(0);
    assert_eq!(effects, 4);
    let policy = snapshot(&target);
    let worker_samples = samples(&manager, &actor, &target, "worker");
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5))); assert!(lifecycle.actual_exit());
    drop(manager);
    let manager = Arc::new(LocalFileManager::new(store.clone(), authorization.clone(), fixture.binding()).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let direct_samples = samples(&manager, &actor, &target, "inprocess");
    assert_eq!(worker_samples["fields"], direct_samples["fields"]);
    assert_eq!(worker_samples["observations"], direct_samples["observations"]);
    assert_eq!(manager.list(&actor, &LocalFileListRequest { directory_ref: child.entry_ref, cursor: None, page_size: 1 }, 40_000_030), Err(FileError::Denied), "RAM refs do not survive owner reconstruction");
    assert_eq!(manager.lookup_directory_publication(&owner, "large.pending").unwrap().unwrap().catalog_state, LocalFileDirectoryCatalogState::Pending);

    let mut manager_only = ServerAuthorizationSnapshot::default();
    manager_only.grants.push(ServerPermissionGrant { permission_id: SERVER_AUTHORIZATION_MODIFY.into(), definition_version: 1, security_epoch: 1 });
    fixture.authorization.set_member_policy(manager_only, "manager.only");
    assert_eq!(manager.published_directory_targets(&actor, &LocalFileDirectoryTargetsRequest { after: None, page_size: 128 }), Err(FileError::Denied));
    let visible = manager.published_directory_targets(&owner, &LocalFileDirectoryTargetsRequest { after: None, page_size: 128 }).unwrap();
    assert_eq!(visible.targets.len(), 3, "three confirmed children, never private root or pending large");
    let proxy_actor = ServerAuthorizationActor::SharedMember(shared_context);
    let proxy_state = fixture.authorization.store.load_member_authorization(&proxy_actor, &fixture.authorization.member, 100).unwrap();
    assert!(matches!(fixture.authorization.store.write(&proxy_actor, &ServerAuthorizationWriteRequest { operation_id: "proxy.private-root".into(), trace_id: "f16".into(),
        mutation: ServerAuthorizationMutation::EditMember { member_id: fixture.authorization.member.clone(), expected_revision: proxy_state.revision, snapshot: fake_root } }, 100), Err(ServerAuthorizationError::Denied)));
    assert_eq!(manager.enter_published_directory(&actor, &target.directory_anchor, 41_000_000), Err(FileError::Denied), "editor metadata is not body/browse authority");
    assert_eq!(manager.publish_directory(&actor, &publish, 41_000_001), Err(FileError::Denied));
    let mut old_session = actor.clone(); if let TrustedFileActor::ServerMember { session_id, .. } = &mut old_session { *session_id = "7".repeat(32); }
    assert_eq!(manager.published_directory_targets(&old_session, &page_request), Err(FileError::Denied));
    fixture.authorization.set_member_policy(policy, "manager.revoked");
    assert_eq!(manager.published_directory_targets(&actor, &page_request), Err(FileError::Denied));
    let previous_owner = manager.enter_published_directory(&owner, &target.directory_anchor, 41_000_001).unwrap();
    let before = manager.known_root_views(&owner).unwrap()[0].security_generation;
    let whole = manager.configure_root(&owner, "root.whole-public", "root", &fixture.connected(), true, Some(before), false).unwrap();
    let withdrawn = manager.configure_root(&owner, "root.whole-withdrawn", "root", &fixture.connected(), false, Some(whole.security_generation), false).unwrap();
    assert!(withdrawn.security_generation > whole.security_generation);
    let after = manager.root_authorization_projection(&owner).unwrap();
    assert!(!after[0].published && after[0].directory_anchors.is_empty(), "generation change cannot revive older child bindings");
    assert_eq!(manager.enter_published_directory(&actor, &target.directory_anchor, 41_000_002), Err(FileError::Denied));
    assert_eq!(manager.list(&owner, &LocalFileListRequest { directory_ref: previous_owner.entry_ref, cursor: None, page_size: 1 }, 41_000_003), Err(FileError::StaleReference),
        "the existing physical root generation contract remains actor independent");
    fs::write(fixture.root.join("directory-publication-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "scope":"production native worker + real A1/PG composition adapter; no Desktop/remote wire/UI/SMB",
        "file_applied_without_catalog":pending,"lost_catalog_ack":lost,"original_op_recovery":recovered,
        "anchor_rows":4,"pending_rows":1,"publication_effect_rows":effects,
        "private_root_not_assignable":true,"owner_refs_and_held_bytes_uninterrupted":true,"remote_old_refs_and_held_bytes_stale":true,
        "ack_same_a1_fence_blocked_complete":true,"later_complete_rechecked":true,
        "whole_root_generation_revocation_preserved":true,"false_to_false_does_not_withdraw_children":true,
        "worker":worker_samples,"inprocess":direct_samples,
        "normal_actual_exit":lifecycle.actual_exit(),"group_template_unchanged_by_personal_edit":true,
    })).unwrap()).unwrap();
    println!("F16 raw evidence: {}", fixture.root.join("directory-publication-results.json").display());
}
