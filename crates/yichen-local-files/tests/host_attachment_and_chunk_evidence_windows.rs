#![cfg(windows)]

#[cfg(feature = "read-diagnostics")]
#[path = "support/read_performance_windows.rs"]
mod read_performance;
#[cfg(feature = "read-diagnostics")]
#[path = "support/page_batch_windows.rs"]
mod page_batch;

use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, TransferSink, TransferSource,
};

#[derive(Clone)]
struct Policy {
    revision: u64,
    root_anchor: String,
    session: String,
    shared_enabled: bool,
    parent_list: bool,
    child_visible: bool,
}
struct Authorization {
    policy: Mutex<Policy>,
    captures: AtomicUsize,
    direct_calls: AtomicUsize,
    change_after_capture: AtomicBool,
}
struct Snapshot {
    policy: Policy,
    local: bool,
    key: String,
}
impl LocalFileActionSnapshot for Snapshot {
    fn revision_key(&self) -> &str {
        &self.key
    }
    fn authorize(
        &self,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        if !self.local
            && ((target.directory_anchor == self.policy.root_anchor
                && action == ServerFileAction::List
                && !self.policy.parent_list)
                || (target.directory_anchor != self.policy.root_anchor
                    && !self.policy.child_visible))
        {
            return Err(FileError::Denied);
        }
        Ok(FileAuthorizationStamp {
            member_revision: self.policy.revision,
        })
    }
}
impl Authorization {
    fn snapshot(&self, actor: &TrustedFileActor) -> Result<Snapshot, FileError> {
        let mut policy = self.policy.lock().expect("fixture policy");
        if let TrustedFileActor::ServerMember { session_id, .. } = actor {
            if !policy.shared_enabled || session_id != &policy.session {
                return Err(FileError::Denied);
            }
        }
        let copied = policy.clone();
        let key = format!(
            "{}:{}:{}:{}:{}",
            copied.revision,
            copied.shared_enabled,
            copied.parent_list,
            copied.child_visible,
            copied.session
        );
        if self.change_after_capture.swap(false, Ordering::SeqCst) {
            policy.revision += 1;
        }
        Ok(Snapshot {
            policy: copied,
            local: actor.is_local_owner(),
            key,
        })
    }
}
impl LocalFileAuthorizationPort for Authorization {
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        action: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        self.direct_calls.fetch_add(1, Ordering::SeqCst);
        self.snapshot(actor)?.authorize(target, action)
    }
    fn action_snapshot(
        &self,
        actor: &TrustedFileActor,
    ) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        self.captures.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Arc::new(self.snapshot(actor)?)))
    }
    fn fenced_effect(
        &self,
        actor: &TrustedFileActor,
        checks: &[(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        for (target, action, stamp) in checks {
            if self.authorize(actor, target, *action)? != *stamp {
                return Err(FileError::Conflict);
            }
        }
        effect()
    }
    fn fenced_root_change(
        &self,
        actor: &TrustedFileActor,
        _: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        if !actor.is_local_owner() {
            return Err(FileError::Denied);
        }
        effect()
    }
    fn fenced_download_acceptance(
        &self,
        actor: &TrustedFileActor,
        target: &FileAuthorizationTarget,
        stamp: FileAuthorizationStamp,
        expected_key: Option<&str>,
        accept: &mut dyn FnMut() -> Result<(), FileError>,
    ) -> Result<(), FileError> {
        let policy = self.policy.lock().expect("held fixture qualification");
        if let TrustedFileActor::ServerMember { session_id, .. } = actor {
            if !policy.shared_enabled
                || session_id != &policy.session
                || expected_key != Some("6".repeat(64).as_str())
            {
                return Err(FileError::Denied);
            }
        }
        let snapshot = Snapshot {
            policy: policy.clone(),
            local: actor.is_local_owner(),
            key: String::new(),
        };
        if snapshot.authorize(target, ServerFileAction::Download)? != stamp {
            return Err(FileError::Conflict);
        }
        let result = accept();
        drop(policy);
        result
    }
    fn fenced_shared_source_attach(
        &self,
        actor: &TrustedFileActor,
        workspace: &str,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>,
    ) -> Result<LocalFileEffectReceipt, FileError> {
        if !actor.is_local_owner()
            || !self.policy.lock().expect("fixture policy").shared_enabled
            || !matches!(workspace, "actual-owned-server" | "other-owned-server")
        {
            return Err(FileError::Denied);
        }
        effect()
    }
}
struct Guard {
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
}
impl AuthorizationGuard for Guard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if context == &self.context && descriptor == &self.descriptor {
            Ok(())
        } else {
            Err(CoreError::AuthorizationDenied)
        }
    }
}
fn unique() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("fixture identifier");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn local_actor() -> TrustedFileActor {
    TrustedFileActor::LocalOwner {
        owner_id: "actual-person".into(),
        personal_workspace_id: "actual-personal-workspace".into(),
        device_id: "actual-device".into(),
    }
}
fn member(session: &str, member_id: &str) -> TrustedFileActor {
    TrustedFileActor::ServerMember {
        workspace_id: "actual-owned-server".into(),
        session_id: session.into(),
        member_id: member_id.into(),
        device_id: "actual-device".into(),
        connection_epoch: if session == "new-session" { 2 } else { 1 },
    }
}
fn guard(
    context: &AuthenticatedTransferContext,
    descriptor: &UnifiedTransferDescriptor,
) -> Arc<Guard> {
    Arc::new(Guard {
        context: context.clone(),
        descriptor: descriptor.clone(),
    })
}

#[test]
#[ignore = "isolated prepared PostgreSQL and only new synthetic NTFS fixtures"]
fn private_reservation_faults_publish_old_refs_and_same_fifo() {
    use std::os::windows::ffi::OsStringExt;
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().canonicalize().unwrap();
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).unwrap();
    let fixture = approved.join(format!("private-reservation-{}", unique()));
    fs::create_dir(&fixture).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    assert_eq!(fixture.parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("F2 private-reservation fixture retained: {}", fixture.display());
    let files = fixture.join("files");
    fs::create_dir(&files).unwrap();
    yichen_file_native::NativeDirectory::open_trusted(&files).expect("strict fixture before PG setup");
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = fixture.join("cluster");
    let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    postgres.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(unique()).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let db = DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&db, &local_files_migration_set().unwrap()).unwrap();
        let authorization = Arc::new(Authorization {
            policy: Mutex::new(Policy { revision: 1, root_anchor: String::new(), session: "old-session".into(), shared_enabled: true, parent_list: true, child_visible: true }),
            captures: AtomicUsize::new(0), direct_calls: AtomicUsize::new(0), change_after_capture: AtomicBool::new(false),
        });
        let manager = Arc::new(LocalFileManager::new(
            Arc::new(PostgresLocalFileStore::new(catalog.connect(&db).unwrap(), catalog.connect(&db).unwrap())), authorization,
            LocalFileHostBinding { owner_person_id: "actual-person".into(), personal_workspace_id: "actual-personal-workspace".into(), shared_server_workspace_id: Some("actual-owned-server".into()) },
        ).unwrap());
        let mut inspect = catalog.connect(&db).unwrap();
        let owner = local_actor();
        let connected = ConnectedRoot { path: files.clone(), source: files.as_os_str().into(), label: "Synthetic".into(), network: false };
        let root = manager.configure_root(&owner, "initial", "root", &connected, false, None, false).unwrap();
        inspect.batch_execute("CREATE FUNCTION yichen_local_files.private_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF TG_OP='INSERT' AND NEW.operation_id='before-create' THEN RAISE EXCEPTION 'synthetic before-create'; END IF; IF TG_OP='UPDATE' AND NEW.operation_id='after-create' AND NEW.state='created' THEN RAISE EXCEPTION 'synthetic after-create'; END IF; RETURN NEW; END $$; CREATE TRIGGER private_fault BEFORE INSERT OR UPDATE ON yichen_local_files.private_control_reservations FOR EACH ROW EXECUTE FUNCTION yichen_local_files.private_fault();").unwrap();
        assert!(manager.configure_private_control(&owner, "before-create", "root").is_err());
        assert_eq!(fs::read_dir(&files).unwrap().count(), 0, "reserve failure precedes every OS create");
        assert_eq!(manager.configure_private_control(&owner, "after-create", "root").unwrap_err(), FileError::EffectUncertain);
        let pending = manager.lookup_effect(&owner, "after-create").unwrap().unwrap();
        assert_eq!(pending.state, LocalFileEffectState::ReconcileRequired);
        let mut binding: serde_json::Value = inspect.query_one("SELECT binding_json FROM yichen_local_files.private_control_reservations WHERE operation_id='after-create'", &[]).unwrap().get(0);
        assert!(binding["created"].is_null());
        let slot: Vec<u16> = serde_json::from_value(binding["name_utf16"].clone()).unwrap();
        let original = files.join(std::ffi::OsString::from_wide(&slot));
        assert_eq!(fs::read_dir(&original).unwrap().count(), 0, "unconfirmed-created control is empty, never a payload destination");
        assert_eq!(manager.configure_private_control(&owner, "after-create", "root").unwrap_err(), FileError::EffectUncertain);
        assert_eq!(fs::read_dir(&files).unwrap().count(), 1, "original unknown operation cannot create again");
        let published = manager.configure_root(&owner, "publish-pending", "root", &connected, true, Some(root.security_generation), false).unwrap();
        let view = manager.enter_root(&owner, "root", 1).unwrap();
        let list = |reference: &str, now| manager.list(&owner, &LocalFileListRequest { directory_ref: reference.into(), cursor: None, page_size: 50 }, now);
        assert!(list(&view.entry_ref, 2).unwrap().entries.is_empty(), "durable slot remains hidden after publication and generation update");
        assert!(matches!(manager.prepare_transfer_sink(&owner, &view.entry_ref, "not-ready.bin", None, "not-ready", 3, FileTransferLimits::default(), 3), Err(FileError::Unavailable)));
        assert_eq!(fs::read_dir(&original).unwrap().count(), 0);
        let moved = files.join("empty-orphan");
        fs::rename(&original, &moved).unwrap();
        let old_directory = list(&view.entry_ref, 4).unwrap().entries.into_iter().find(|entry| entry.display_name == "empty-orphan").unwrap();
        // Synthetic external writes exercise old-view exclusion, not application
        // payload admission. The failed production create above left an empty object.
        fs::write(moved.join("proof.bin"), b"synthetic-private").unwrap();
        let old_file = list(&old_directory.entry_ref, 5).unwrap().entries.into_iter().next().unwrap();
        let mut held_source = manager.transfer_source(&owner, &old_file.entry_ref, &old_file.revision, FileTransferLimits::default(), 6).unwrap();
        let source_object = held_source.describe().unwrap().object;
        let native = yichen_file_native::NativeDirectory::open_trusted(&files).unwrap();
        let actual = native.metadata(std::ffi::OsStr::new("empty-orphan")).unwrap();
        drop(native);
        inspect.batch_execute("DROP TRIGGER private_fault ON yichen_local_files.private_control_reservations; DROP FUNCTION yichen_local_files.private_fault();").unwrap();
        binding["created"] = serde_json::to_value(StoredDirectoryIdentityProof { identity: actual.identity.into(), creation_time: actual.creation_time }).unwrap();
        inspect.execute("UPDATE yichen_local_files.private_control_reservations SET binding_json=$1,state='created' WHERE operation_id='after-create'", &[&binding]).unwrap();
        assert!(list(&view.entry_ref, 7).unwrap().entries.is_empty(), "known private entity is excluded after hostile rename");
        assert_eq!(list(&old_directory.entry_ref, 8).unwrap_err(), FileError::Denied);
        assert_eq!(manager.read_preview(&owner, &old_file.entry_ref, &old_file.revision, 32, 9), Err(FileError::Denied));
        assert!(matches!(manager.transfer_source(&owner, &old_file.entry_ref, &old_file.revision, FileTransferLimits::default(), 10), Err(FileError::Denied)));
        assert_eq!(held_source.read_chunk(&source_object, 0, 1), Err(CoreError::AuthorizationDenied));
        assert_eq!(manager.lookup_effect(&owner, "after-create").unwrap().unwrap().state, LocalFileEffectState::ReconcileRequired, "entity observation is not an invented successful command receipt");
        let later = manager.mutate(&owner, &LocalFileMutationRequest { operation_id: "later-valid".into(), mutation: LocalFileMutation::CreateFile { parent_ref: view.entry_ref.clone(), name: "later.bin".into() } }, 11).unwrap();
        assert_eq!(later.state, LocalFileEffectState::Applied);
        assert!(later.accepted_sequence.unwrap() > pending.accepted_sequence.unwrap());
        let unpublished = manager.configure_root(&owner, "unpublish", "root", &connected, false, Some(published.security_generation), false).unwrap();
        inspect.batch_execute("CREATE FUNCTION yichen_local_files.bind_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.binding_json->'private_control'<>'null'::jsonb THEN RAISE EXCEPTION 'synthetic catalog-bind loss'; END IF; RETURN NEW; END $$; CREATE TRIGGER bind_fault BEFORE UPDATE ON yichen_local_files.roots FOR EACH ROW EXECUTE FUNCTION yichen_local_files.bind_fault();").unwrap();
        assert_eq!(manager.configure_private_control(&owner, "before-bind", "root").unwrap_err(), FileError::EffectUncertain);
        let known: serde_json::Value = inspect.query_one("SELECT binding_json FROM yichen_local_files.private_control_reservations WHERE operation_id='before-bind' AND state='created'", &[]).unwrap().get(0);
        assert!(!known["created"].is_null(), "created entity survives catalog transaction failure");
        let known_slot: Vec<u16> = serde_json::from_value(known["name_utf16"].clone()).unwrap();
        let known_path = files.join(std::ffi::OsString::from_wide(&known_slot));
        assert_eq!(fs::read_dir(&known_path).unwrap().count(), 0, "catalog failure never makes the native object a payload destination");
        fs::rename(&known_path, files.join("known-orphan")).unwrap();
        let unbound_view = manager.enter_root(&owner, "root", 12).unwrap();
        assert!(!list(&unbound_view.entry_ref, 13).unwrap().entries.iter().any(|entry| entry.display_name == "known-orphan"));
        inspect.batch_execute("DROP TRIGGER bind_fault ON yichen_local_files.roots; DROP FUNCTION yichen_local_files.bind_fault();").unwrap();
        let bound = manager.configure_private_control(&owner, "ready-private", "root").unwrap();
        assert_eq!(bound.security_generation, unpublished.security_generation);
        let state: String = inspect.query_one("SELECT state FROM yichen_local_files.private_control_reservations WHERE operation_id='ready-private'", &[]).unwrap().get(0);
        assert_eq!(state, "bound");
        let parent = manager.enter_root(&owner, "root", 14).unwrap();
        let _sink = manager.prepare_transfer_sink(&owner, &parent.entry_ref, "ready.bin", None, "ready-stage", 3, FileTransferLimits::default(), 15).unwrap();
        let control = bound.private_control.unwrap();
        let ready = files.join(std::ffi::OsString::from_wide(&control.name_utf16));
        assert_eq!(fs::read_dir(ready).unwrap().count(), 1, "payload staging begins only after durable identity and bound catalog");
    }));
    postgres.stop(StopReason::UserRequest).expect("stop only owned private-reservation fixture");
    if let Err(payload) = outcome { std::panic::resume_unwind(payload); }
}

#[test]
#[ignore = "isolated prepared PostgreSQL and only new synthetic NTFS fixtures"]
fn root_continuity_cold_reopen_unavailable_quarantine_and_owner_rebind() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent().unwrap().parent().unwrap().canonicalize().unwrap();
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).unwrap();
    let fixture = approved.join(format!("continuity-{}", unique()));
    fs::create_dir(&fixture).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    assert_eq!(fixture.parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("F2 continuity fixture retained: {}", fixture.display());
    let files = fixture.join("files");
    fs::create_dir(&files).unwrap();
    fs::write(files.join("source.bin"), b"original-synthetic").unwrap();
    {
        let native = yichen_file_native::NativeDirectory::open_trusted(&files)
            .expect("strict native synthetic-root open before database setup");
        native.continuity_evidence().expect("same-handle synthetic-root continuity before database setup");
    }
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = fixture.join("cluster");
    let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    postgres.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(unique()).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let db = DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&db, &local_files_migration_set().unwrap()).unwrap();
        let authorization = Arc::new(Authorization {
            policy: Mutex::new(Policy {
                revision: 1, root_anchor: String::new(), session: "old-session".into(),
                shared_enabled: true, parent_list: true, child_visible: true,
            }), captures: AtomicUsize::new(0), direct_calls: AtomicUsize::new(0),
            change_after_capture: AtomicBool::new(false),
        });
        let open_manager = || LocalFileManager::new(
            Arc::new(PostgresLocalFileStore::new(catalog.connect(&db).unwrap(), catalog.connect(&db).unwrap())),
            authorization.clone(), LocalFileHostBinding {
                owner_person_id: "actual-person".into(), personal_workspace_id: "actual-personal-workspace".into(),
                shared_server_workspace_id: Some("actual-owned-server".into()),
            },
        ).unwrap();
        let owner = local_actor();
        let connected = ConnectedRoot {
            path: files.clone(), source: files.as_os_str().into(), label: "Synthetic".into(), network: false,
        };
        let manager = open_manager();
        let root = manager.configure_root(&owner, "initial", "root", &connected, true, None, false).unwrap();
        assert!(root.continuity.as_ref().unwrap().directories.len() >= 2);
        authorization.policy.lock().unwrap().root_anchor = identity_anchor(root.identity);
        drop(manager);
        let manager = open_manager();
        let actor = member("old-session", "source-member");
        manager.enter_root(&actor, "root", 1).expect("cold reopen preserves existing permission");
        let mut inspect = catalog.connect(&db).unwrap();
        let mut stored = || inspect.query_one("SELECT binding_json FROM yichen_local_files.roots WHERE root_id='root'", &[]).unwrap().get::<_, serde_json::Value>(0);
        // An absent path is not contradictory object evidence and does not revoke its ACL.
        let held = fixture.join("held-original");
        fs::rename(&files, &held).unwrap();
        assert!(manager.enter_root(&actor, "root", 2).is_err());
        assert!(stored().get("identity_quarantine").is_none());
        fs::rename(&held, &files).unwrap();
        manager.enter_root(&actor, "root", 3).expect("same original entity recovers after unavailable");
        // A same-name new entity is definite contradiction, not a source retry.
        fs::rename(&files, &held).unwrap();
        fs::create_dir(&files).unwrap();
        fs::write(files.join("source.bin"), b"replacement-synthetic").unwrap();
        assert_eq!(manager.enter_root(&actor, "root", 4).unwrap_err(), FileError::Conflict);
        let quarantined = stored();
        assert_eq!(quarantined["identity_quarantine"]["reason"], "entity_or_birth_changed");
        assert_eq!(quarantined["identity"], serde_json::to_value(root.identity).unwrap());
        assert_eq!(manager.configure_root(&owner, "no-rebind", "root", &connected, true, Some(root.security_generation), false).unwrap_err(), FileError::Conflict);
        drop(manager);
        let manager = open_manager();
        assert_eq!(manager.enter_root(&actor, "root", 5).unwrap_err(), FileError::Conflict);
        let rebound = manager.configure_root(&owner, "owner-rebind", "root", &connected, true, Some(root.security_generation), true).unwrap();
        assert!(rebound.identity_quarantine.is_none());
        assert_ne!(rebound.identity, root.identity);
        assert_eq!(rebound.security_generation, root.security_generation + 1);
        manager.enter_root(&owner, "root", 6).expect("actual owner rebind admits the new generation");
    }));
    postgres.stop(StopReason::UserRequest).expect("stop only owned continuity fixture");
    if let Err(payload) = outcome { std::panic::resume_unwind(payload); }
}

#[test]
#[ignore = "isolated prepared PostgreSQL and only new synthetic NTFS fixtures"]
fn source_acceptance_is_short_current_fence_without_file_effect_intake() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).unwrap();
    let fixture = approved.join(format!("source-acceptance-{}", unique()));
    fs::create_dir(&fixture).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    assert_eq!(
        fixture.parent(),
        Some(approved.canonicalize().unwrap().as_path())
    );
    println!(
        "F2 source-acceptance fixture retained: {}",
        fixture.display()
    );
    let files = fixture.join("files");
    fs::create_dir(&files).unwrap();
    fs::write(files.join("source.bin"), b"source-data").unwrap();
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = fixture.join("cluster");
    let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    postgres.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(unique()).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let db = DatabaseTarget::workspace(&key);
        catalog
            .apply_migrations(&db, &local_files_migration_set().unwrap())
            .unwrap();
        let authorization = Arc::new(Authorization {
            policy: Mutex::new(Policy {
                revision: 1,
                root_anchor: String::new(),
                session: "old-session".into(),
                shared_enabled: true,
                parent_list: true,
                child_visible: true,
            }),
            captures: AtomicUsize::new(0),
            direct_calls: AtomicUsize::new(0),
            change_after_capture: AtomicBool::new(false),
        });
        let store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&db).unwrap(),
            catalog.connect(&db).unwrap(),
        ));
        let manager = Arc::new(
            LocalFileManager::new(
                store,
                authorization.clone(),
                LocalFileHostBinding {
                    owner_person_id: "actual-person".into(),
                    personal_workspace_id: "actual-personal-workspace".into(),
                    shared_server_workspace_id: Some("actual-owned-server".into()),
                },
            )
            .unwrap(),
        );
        let owner = local_actor();
        let connected = ConnectedRoot {
            path: files.clone(),
            source: files.as_os_str().into(),
            label: "Synthetic".into(),
            network: false,
        };
        let root = manager
            .configure_root(&owner, "publish", "root", &connected, true, None, false)
            .unwrap();
        authorization.policy.lock().unwrap().root_anchor = identity_anchor(root.identity);
        let actor = member("old-session", "source-member");
        let root_view = manager.enter_root(&actor, "root", 1).unwrap();
        let entry = manager
            .list(
                &actor,
                &LocalFileListRequest {
                    directory_ref: root_view.entry_ref,
                    cursor: None,
                    page_size: 8,
                },
                2,
            )
            .unwrap()
            .entries
            .into_iter()
            .find(|entry| entry.display_name == "source.bin")
            .unwrap();
        let source = manager
            .transfer_source(
                &actor,
                &entry.entry_ref,
                &entry.revision,
                FileTransferLimits::default(),
                3,
            )
            .unwrap();
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: "actual-owned-server".into(),
                transfer_id: "one-canonical-task".into(),
                idempotency_key: "one-save-intent".into(),
            },
            direction: TransferDirection::Download,
            source: source.describe().unwrap().object,
            sink: TransferObjectRef {
                domain: "system.local_file_manager".into(),
                object_id: "trusted-save-intent".into(),
                version: "expected-destination".into(),
                binding_generation: 1,
            },
            total_bytes: 11,
            chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: None,
        };
        let context = AuthenticatedTransferContext {
            source_id: "actual-owned-server".into(),
            actor: TransferActor::ServerMember {
                member_id: "source-member".into(),
                device_id: "actual-device".into(),
            },
            session_binding: "old-session".into(),
            connection_epoch: 1,
        };
        let mut inspect = catalog.connect(&db).unwrap();
        let before: i64 = inspect
            .query_one("SELECT count(*) FROM yichen_local_files.effects", &[])
            .unwrap()
            .get(0);
        let key = "6".repeat(64);
        let mut calls = 0;
        assert_eq!(
            source
                .with_download_acceptance(&context, &descriptor, Some(&key), || {
                    calls += 1;
                    Ok("canonical-CAS-only")
                })
                .unwrap(),
            "canonical-CAS-only"
        );
        assert_eq!(calls, 1);
        let after: i64 = inspect
            .query_one("SELECT count(*) FROM yichen_local_files.effects", &[])
            .unwrap()
            .get(0);
        assert_eq!(
            before, after,
            "read acceptance has no fictitious effect/accepted sequence"
        );
        assert_eq!(
            source.with_download_acceptance(&context, &descriptor, Some(&key), || Err::<(), _>(
                FileError::StorageUnavailable
            )),
            Err(FileError::StorageUnavailable)
        );
        assert_eq!(
            source.with_download_acceptance(&context, &descriptor, None, || {
                calls += 1;
                Ok(())
            }),
            Err(FileError::Denied)
        );
        assert_eq!(
            source.with_download_acceptance(&context, &descriptor, Some(&"7".repeat(64)), || {
                calls += 1;
                Ok(())
            }),
            Err(FileError::Denied)
        );
        let mut wrong = context.clone();
        wrong.actor = TransferActor::ServerMember {
            member_id: "other-member".into(),
            device_id: "actual-device".into(),
        };
        assert_eq!(
            source.with_download_acceptance(&wrong, &descriptor, Some(&key), || {
                calls += 1;
                Ok(())
            }),
            Err(FileError::Denied)
        );
        let mut wrong = descriptor.clone();
        wrong.source.version = "stale-source".into();
        assert_eq!(
            source.with_download_acceptance(&context, &wrong, Some(&key), || {
                calls += 1;
                Ok(())
            }),
            Err(FileError::Conflict)
        );
        authorization
            .change_after_capture
            .store(true, Ordering::SeqCst);
        assert_eq!(
            source.with_download_acceptance(&context, &descriptor, Some(&key), || {
                calls += 1;
                Ok(())
            }),
            Err(FileError::Conflict)
        );
        authorization.policy.lock().unwrap().shared_enabled = false;
        assert_eq!(
            source.with_download_acceptance(&context, &descriptor, Some(&key), || {
                calls += 1;
                Ok(())
            }),
            Err(FileError::Denied)
        );
        assert_eq!(
            calls, 1,
            "rejected current source/actor/key never invokes canonical acceptance"
        );
    }));
    postgres
        .stop(StopReason::UserRequest)
        .expect("stop only owned source-acceptance fixture");
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}

#[test]
#[ignore = "isolated prepared PostgreSQL and only new synthetic NTFS fixtures"]
fn late_source_binding_current_views_renewal_and_incremental_chunk_evidence() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .canonicalize()
        .expect("workspace");
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).expect("fixture parent");
    let approved = approved.canonicalize().expect("absolute fixture parent");
    assert_eq!(
        approved,
        workspace.join(".validation/local-file-management-20261005")
    );
    let fixture = approved.join(format!("binding-evidence-{}", unique()));
    fs::create_dir(&fixture).expect("unique fixture");
    let fixture = fixture.canonicalize().expect("absolute owned fixture");
    assert_eq!(fixture.parent(), Some(approved.as_path()));
    println!("F2 new-contract fixture retained: {}", fixture.display());
    let files = fixture.join("files");
    fs::create_dir(&files).expect("synthetic files");
    let body = b"abcdefghijkl";
    fs::write(files.join("source.bin"), body).expect("synthetic source");
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"))
            .canonicalize()
            .expect("runtime");
    let cluster = fixture.join("cluster");
    let credential =
        BootstrapCredential::from_secret("9".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("fresh cluster");
    let mut postgres =
        PostgresProcessManager::new(&runtime, &cluster, credential).expect("owned process");
    postgres.start().expect("start only own cluster");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().expect("catalog");
        let key = WorkspaceDatabaseKey::new(unique()).expect("personal database key");
        catalog
            .ensure_workspace_database(&key)
            .expect("own database");
        let target = DatabaseTarget::workspace(&key);
        catalog
            .apply_migrations(&target, &local_files_migration_set().expect("migration3"))
            .expect("own domain schema");
        let authorization = Arc::new(Authorization {
            policy: Mutex::new(Policy {
                revision: 1,
                root_anchor: String::new(),
                session: "old-session".into(),
                shared_enabled: false,
                parent_list: true,
                child_visible: true,
            }),
            captures: AtomicUsize::new(0),
            direct_calls: AtomicUsize::new(0),
            change_after_capture: AtomicBool::new(false),
        });
        let store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("intent DB"),
            catalog.connect(&target).expect("effect DB"),
        ));
        let host = LocalFileHostBinding {
            owner_person_id: "actual-person".into(),
            personal_workspace_id: "actual-personal-workspace".into(),
            shared_server_workspace_id: None,
        };
        let manager = Arc::new(
            LocalFileManager::new(store.clone(), authorization.clone(), host.clone())
                .expect("one physical owner"),
        );
        let same_manager = manager.clone();
        let owner = local_actor();
        let connected = ConnectedRoot {
            path: files.clone(),
            source: files.as_os_str().into(),
            label: "Synthetic root".into(),
            network: false,
        };
        let root = manager
            .configure_root(&owner, "configure", "root", &connected, false, None, false)
            .expect("personal root without server");
        authorization.policy.lock().unwrap().root_anchor = identity_anchor(root.identity);
        manager
            .configure_private_control(&owner, "private", "root")
            .expect("internal control");
        let personal = manager
            .enter_root(&owner, "root", 1)
            .expect("personal works before server");
        assert!(
            manager
                .list(
                    &owner,
                    &LocalFileListRequest {
                        directory_ref: personal.entry_ref.clone(),
                        cursor: None,
                        page_size: 10
                    },
                    2
                )
                .expect("personal list")
                .entries
                .iter()
                .any(|entry| entry.display_name == "source.bin")
        );
        assert!(matches!(
            manager.enter_root(&member("old-session", "source-member"), "root", 2),
            Err(FileError::Denied)
        ));
        assert_eq!(
            manager.attach_shared_source(&owner, "wire-not-proof", "wire-source", 0),
            Err(FileError::Denied)
        );
        authorization.policy.lock().unwrap().shared_enabled = true;
        assert_eq!(
            manager
                .attach_shared_source(&owner, "attach", "actual-owned-server", 0)
                .expect("native confirmed source"),
            LocalFileSharedSourceBinding {
                workspace_id: Some("actual-owned-server".into()),
                version: 1
            }
        );
        assert_eq!(manager.host_binding().owner_person_id, host.owner_person_id);
        assert!(
            Arc::ptr_eq(&manager, &same_manager),
            "attachment retains the same physical owner manager"
        );
        assert_eq!(
            manager
                .attach_shared_source(&owner, "same-source", "actual-owned-server", 1)
                .unwrap()
                .version,
            1
        );
        assert_eq!(
            manager.attach_shared_source(&owner, "different-source", "other-owned-server", 1),
            Err(FileError::Conflict)
        );
        assert_eq!(
            manager
                .shared_source_binding()
                .unwrap()
                .workspace_id
                .as_deref(),
            Some("actual-owned-server")
        );
        manager
            .configure_root(&owner, "publish", "root", &connected, true, Some(1), false)
            .expect("publish current root");
        let old_member = member("old-session", "source-member");
        let browse = manager
            .enter_root(&old_member, "root", 3)
            .expect("source member qualification");
        let direct_before = authorization.direct_calls.load(Ordering::SeqCst);
        let captures_before = authorization.captures.load(Ordering::SeqCst);
        let entry = manager
            .list(
                &old_member,
                &LocalFileListRequest {
                    directory_ref: browse.entry_ref.clone(),
                    cursor: None,
                    page_size: 10,
                },
                4,
            )
            .expect("one policy matrix")
            .entries
            .into_iter()
            .find(|entry| entry.display_name == "source.bin")
            .unwrap();
        assert_eq!(
            authorization.direct_calls.load(Ordering::SeqCst),
            direct_before,
            "per-child actions do not invoke DB-style individual authorize"
        );
        assert_eq!(
            authorization.captures.load(Ordering::SeqCst) - captures_before,
            2,
            "one start and one full end qualification"
        );
        let mut source = manager
            .transfer_source(
                &old_member,
                &entry.entry_ref,
                &entry.revision,
                FileTransferLimits::default(),
                5,
            )
            .expect("fixed source handle");
        let source_object = source.describe().unwrap().object;
        let viewer = member("old-session", "other-viewer");
        source
            .authorize_view_for(&viewer)
            .expect("current independent viewer");
        authorization.policy.lock().unwrap().child_visible = false;
        assert_eq!(source.authorize_view_for(&viewer), Err(FileError::Denied));
        authorization.policy.lock().unwrap().child_visible = true;
        authorization.policy.lock().unwrap().parent_list = false;
        assert_eq!(source.authorize_view_for(&viewer), Err(FileError::Denied));
        authorization.policy.lock().unwrap().parent_list = true;
        authorization
            .change_after_capture
            .store(true, Ordering::SeqCst);
        assert!(
            matches!(
                manager.list(
                    &old_member,
                    &LocalFileListRequest {
                        directory_ref: browse.entry_ref,
                        cursor: None,
                        page_size: 10
                    },
                    6
                ),
                Err(FileError::Conflict)
            ),
            "catalog/revision change discards page"
        );
        authorization.policy.lock().unwrap().session = "new-session".into();
        let new_member = member("new-session", "source-member");
        assert_eq!(
            source.read_chunk(&source_object, 0, 4),
            Err(CoreError::AuthorizationDenied)
        );
        assert_eq!(
            source.reauthenticate_source(&member("new-session", "different-member")),
            Err(FileError::Denied)
        );
        source
            .reauthenticate_source(&new_member)
            .expect("same source task owner renews qualification");
        assert_eq!(source.describe().unwrap().object, source_object);
        assert_eq!(source.read_chunk(&source_object, 4, 4).unwrap(), b"efgh");
        let parent = manager.enter_root(&owner, "root", 7).unwrap();
        assert!(matches!(
            manager.prepare_download_receiver(
                &owner,
                &parent.entry_ref,
                "too-many.bin",
                None,
                "too-many",
                65_537 * 4,
                FileTransferLimits {
                    max_object_bytes: 1_000_000,
                    max_chunk_bytes: 4
                },
                8
            ),
            Err(FileError::LimitExceeded)
        ));
        let mut sink = manager
            .prepare_download_receiver(
                &owner,
                &parent.entry_ref,
                "download.bin",
                None,
                "download",
                12,
                FileTransferLimits::default(),
                8,
            )
            .unwrap();
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: "actual-owned-server".into(),
                transfer_id: "source-canonical-task".into(),
                idempotency_key: "download".into(),
            },
            direction: TransferDirection::Download,
            source: source_object.clone(),
            sink: sink.sink_object().clone(),
            total_bytes: 12,
            chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: None,
        };
        let context = AuthenticatedTransferContext {
            source_id: "actual-owned-server".into(),
            actor: TransferActor::ServerMember {
                member_id: "source-member".into(),
                device_id: "actual-device".into(),
            },
            session_binding: "new-session".into(),
            connection_epoch: 2,
        };
        let source_guard = guard(&context, &descriptor);
        let mut budget_sink = manager
            .prepare_download_receiver(
                &owner,
                &parent.entry_ref,
                "budget.bin",
                None,
                "budget",
                65_537 * 4,
                FileTransferLimits::default(),
                8,
            )
            .unwrap();
        let mut too_many = descriptor.clone();
        too_many.identity.idempotency_key = "budget".into();
        too_many.identity.transfer_id = "budget-task".into();
        too_many.total_bytes = 65_537 * 4;
        too_many.sink = budget_sink.sink_object().clone();
        assert_eq!(
            budget_sink.bind_download_descriptor(&too_many, &context, guard(&context, &too_many)),
            Err(FileError::LimitExceeded),
            "negotiated small chunks reject at descriptor admission, before bytes"
        );
        drop(budget_sink);
        sink.bind_download_descriptor(&descriptor, &context, source_guard.clone())
            .unwrap();
        let stage = sink.staging_id().to_owned();
        assert_eq!(
            sink.authorize_view_for(&member("new-session", "other-viewer")),
            Err(FileError::Unavailable),
            "uncommitted new destination remains anonymous"
        );
        for offset in [0, 4, 8] {
            sink.write_chunk(
                &descriptor,
                &stage,
                offset,
                &body[offset as usize..offset as usize + 4],
            )
            .unwrap();
        }
        assert!(
            sink.verified_staging_chunks(&descriptor, &stage, None, 2)
                .unwrap()
                .chunks
                .is_empty(),
            "length alone is not verified provenance"
        );
        let bad = VerifiedTransferChunk {
            offset: 0,
            length: 4,
            sha256: "0".repeat(64),
        };
        assert_eq!(
            sink.record_verified_download_chunk(&descriptor, &stage, &bad),
            Err(FileError::Conflict)
        );
        for offset in [0, 8] {
            sink.record_verified_download_chunk(
                &descriptor,
                &stage,
                &VerifiedTransferChunk {
                    offset,
                    length: 4,
                    sha256: sha(&body[offset as usize..offset as usize + 4]),
                },
            )
            .unwrap();
        }
        let first = sink
            .verified_staging_chunks(&descriptor, &stage, None, 1)
            .unwrap();
        assert_eq!(first.chunks[0].offset, 0);
        assert_eq!(first.next_after_offset, Some(0));
        assert_eq!(
            sink.verified_staging_chunks(&descriptor, &stage, first.next_after_offset, 1)
                .unwrap()
                .chunks[0]
                .offset,
            8,
            "missing digest evidence is not invented"
        );
        assert_eq!(
            sink.write_chunk(&descriptor, &stage, 0, b"xxxx"),
            Err(CoreError::Conflict),
            "verified range cannot be rewritten with different bytes"
        );
        sink.record_verified_download_chunk(
            &descriptor,
            &stage,
            &VerifiedTransferChunk {
                offset: 4,
                length: 4,
                sha256: sha(b"efgh"),
            },
        )
        .unwrap();
        assert!(matches!(
            sink.verified_staging_chunks(&descriptor, &stage, None, 257),
            Err(FileError::LimitExceeded)
        ));
        drop(sink);
        let mut sink = manager
            .resume_download_receiver(&owner, &stage, &descriptor, &context, source_guard.clone())
            .unwrap();
        let evidence = sink
            .verified_staging_chunks(&descriptor, &stage, None, 256)
            .unwrap();
        assert_eq!(evidence.chunks.len(), 3);
        let mut stream = Sha256::new();
        for chunk in evidence.chunks {
            let bytes = sink
                .read_chunk(&descriptor, &stage, chunk.offset, chunk.length)
                .unwrap();
            assert_eq!(sha(&bytes), chunk.sha256);
            stream.update(bytes);
        }
        let whole: String = stream
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(whole, sha(body));
        let receipt = sink
            .commit(
                CommitRequest {
                    descriptor: &descriptor,
                    staging_id: &stage,
                    sha256: &whole,
                },
                &context,
                source_guard.as_ref(),
            )
            .expect("one actual publication");
        assert_eq!(receipt.storage_owner, "actual-person");
        assert_eq!(
            sink.write_chunk(&descriptor, &stage, 0, b"xxxx"),
            Err(CoreError::Conflict)
        );
        assert_eq!(
            sink.read_chunk(&descriptor, &stage, 0, 4),
            Err(CoreError::Conflict),
            "a create-only stage is no longer a public read shortcut"
        );
        assert_eq!(
            sink.lookup_receipt(&descriptor, &context).unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(
            sink.commit(
                CommitRequest {
                    descriptor: &descriptor,
                    staging_id: &stage,
                    sha256: &whole
                },
                &context,
                source_guard.as_ref()
            )
            .unwrap(),
            receipt
        );
        sink.authorize_view_for(&member("new-session", "other-viewer"))
            .expect("published actual entity has current visible metadata");
        let mut unknown = manager
            .prepare_download_receiver(
                &owner,
                &parent.entry_ref,
                "unknown.bin",
                None,
                "unknown",
                4,
                FileTransferLimits::default(),
                9,
            )
            .unwrap();
        let mut unknown_descriptor = descriptor.clone();
        unknown_descriptor.identity.idempotency_key = "unknown".into();
        unknown_descriptor.identity.transfer_id = "unknown-task".into();
        unknown_descriptor.sink = unknown.sink_object().clone();
        unknown_descriptor.total_bytes = 4;
        unknown
            .bind_download_descriptor(
                &unknown_descriptor,
                &context,
                guard(&context, &unknown_descriptor),
            )
            .unwrap();
        let unknown_stage = unknown.staging_id().to_owned();
        unknown
            .write_chunk(&unknown_descriptor, &unknown_stage, 0, b"abcd")
            .unwrap();
        let mut fixture_db = catalog.connect(&target).unwrap();
        fixture_db.execute("INSERT INTO yichen_local_files.effects(actor_binding,operation_id,request_digest,intent_json,state) SELECT actor_binding,'unknown',repeat('a',64),'{}'::jsonb,'effect_started' FROM yichen_local_files.staging WHERE staging_id=$1", &[&unknown_stage]).unwrap();
        assert_eq!(
            unknown.write_chunk(&unknown_descriptor, &unknown_stage, 0, b"xxxx"),
            Err(CoreError::EffectUncertain)
        );
        assert_eq!(
            unknown.read_chunk(&unknown_descriptor, &unknown_stage, 0, 4),
            Err(CoreError::EffectUncertain)
        );
        assert!(!files.join("unknown.bin").exists());
        authorization.policy.lock().unwrap().shared_enabled = false;
        assert_eq!(
            source.authorize_view_for(&member("new-session", "other-viewer")),
            Err(FileError::Denied)
        );
        assert!(
            manager.enter_root(&owner, "root", 10).is_ok(),
            "closing sharing preserves the same personal owner domain"
        );
        assert_eq!(
            manager
                .shared_source_binding()
                .unwrap()
                .workspace_id
                .as_deref(),
            Some("actual-owned-server")
        );
        assert_eq!(fs::read(files.join("download.bin")).unwrap(), body);
    }));
    postgres
        .stop(StopReason::UserRequest)
        .expect("stop only fixture-owned process");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
