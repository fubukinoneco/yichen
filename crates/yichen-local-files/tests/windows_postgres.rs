#![cfg(windows)]

use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use yichen_contracts::*;
use yichen_file_native::{ConnectedRoot, NativeDirectory};
use yichen_local_files::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, CoreError, CoreLimits, TransferSession, TransferSink,
    TransferSource,
};

// This owner-only test adapter proves port ordering/failure behavior. It is not
// evidence for A1's PostgreSQL authorization locks, which have their own tests.
#[derive(Default)]
struct OwnerAuthorization {
    deny_effect: AtomicBool,
    fail_after_effect: AtomicBool,
    allow_members: AtomicBool,
    denied_member: Mutex<Option<String>>,
    effect_gate: Mutex<(bool, bool)>,
    gate_changed: Condvar,
    effect_calls: AtomicUsize,
}
impl LocalFileAuthorizationPort for OwnerAuthorization {
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        _: &FileAuthorizationTarget,
        _: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        if !actor.is_local_owner() && !self.allow_members.load(Ordering::SeqCst) {
            return Err(FileError::Denied);
        }
        if let TrustedFileActor::ServerMember { member_id, .. } = actor {
            if self
                .denied_member
                .lock()
                .expect("fixture member gate")
                .as_ref()
                == Some(member_id)
            {
                return Err(FileError::Denied);
            }
        }
        Ok(FileAuthorizationStamp { member_revision: 1 })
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
        self.effect_calls.fetch_add(1, Ordering::SeqCst);
        let mut gate = self.effect_gate.lock().expect("fixture effect gate");
        if gate.0 {
            gate.1 = true;
            self.gate_changed.notify_all();
            while gate.0 {
                gate = self.gate_changed.wait(gate).expect("fixture gate wait");
            }
        }
        drop(gate);
        if self.deny_effect.load(Ordering::SeqCst) {
            return Err(FileError::Denied);
        }
        for (target, action, expected) in checks {
            if self.authorize(actor, target, *action)? != *expected {
                return Err(FileError::Denied);
            }
        }
        let receipt = effect()?;
        if self.fail_after_effect.load(Ordering::SeqCst) {
            return Err(FileError::EffectUncertain);
        }
        Ok(receipt)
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
}
struct OwnerTransferGuard;
impl AuthorizationGuard for OwnerTransferGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        _: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if !matches!(context.actor, TransferActor::LocalCaller { .. }) {
            return Err(CoreError::AuthorizationDenied);
        }
        Ok(())
    }
}
struct SharedTransferGuard;
impl AuthorizationGuard for SharedTransferGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        _: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if context.source_id != "fixture-shared"
            || context.session_binding != "member-session-1"
            || !matches!(&context.actor, TransferActor::ServerMember { member_id, device_id }
                if member_id == "member-1" && device_id == "member-device-1")
        {
            return Err(CoreError::AuthorizationDenied);
        }
        Ok(())
    }
}
fn random_hex() -> String {
    let mut value = [0u8; 16];
    getrandom::fill(&mut value).expect("fresh isolated key");
    value.iter().map(|b| format!("{b:02x}")).collect()
}
fn request(id: &str, parent: &str, name: &str) -> LocalFileMutationRequest {
    LocalFileMutationRequest {
        operation_id: id.into(),
        mutation: LocalFileMutation::CreateFile {
            parent_ref: parent.into(),
            name: name.into(),
        },
    }
}
fn wait_accepted(manager: &LocalFileManager, actor: &TrustedFileActor, operation: &str) -> u64 {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(sequence) = manager
            .lookup_effect(actor, operation)
            .expect("queue fixture lookup")
            .and_then(|receipt| receipt.accepted_sequence)
        {
            return sequence;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "operation never reached durable intake"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
struct HeldFixtureGate(Arc<OwnerAuthorization>);
impl Drop for HeldFixtureGate {
    fn drop(&mut self) {
        self.0.effect_gate.lock().expect("release fixture gate").0 = false;
        self.0.gate_changed.notify_all();
    }
}
fn hold_effect_gate(authorization: &Arc<OwnerAuthorization>) -> HeldFixtureGate {
    *authorization.effect_gate.lock().expect("hold effect gate") = (true, false);
    HeldFixtureGate(authorization.clone())
}
fn wait_effect_gate(authorization: &OwnerAuthorization) {
    let gate = authorization.effect_gate.lock().expect("effect gate");
    let (gate, timeout) = authorization
        .gate_changed
        .wait_timeout_while(gate, std::time::Duration::from_secs(10), |gate| !gate.1)
        .expect("bounded effect gate wait");
    assert!(
        !timeout.timed_out() && gate.1,
        "first operation did not enter its effect turn"
    );
}
fn assert_rejected(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    operation: &str,
    failure: LocalFileEffectFailure,
) {
    let receipt = manager
        .lookup_effect(actor, operation)
        .expect("terminal failure lookup")
        .expect("accepted failure receipt");
    assert_eq!(receipt.state, LocalFileEffectState::Rejected);
    assert_eq!(receipt.failure, Some(failure));
    assert!(receipt.accepted_sequence.is_some());
}
fn list_entry(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    parent: &LocalFileEntryView,
    name: &str,
    now: u64,
) -> LocalFileEntryView {
    manager
        .list(
            actor,
            &LocalFileListRequest {
                directory_ref: parent.entry_ref.clone(),
                cursor: None,
                page_size: 100,
            },
            now,
        )
        .expect("current one-level fixture listing")
        .entries
        .into_iter()
        .find(|entry| entry.display_name == name)
        .expect("exact fixture entry")
}

#[test]
#[ignore = "requires the prepared isolated PostgreSQL Windows runtime"]
fn owner_domain_uses_real_handles_and_durable_independent_receipts() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .canonicalize()
        .expect("workspace");
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).expect("approved validation directory");
    let approved = approved.canonicalize().expect("approved absolute root");
    assert_eq!(
        approved,
        workspace.join(".validation/local-file-management-20261005")
    );
    let fixture = approved.join(format!("domain-{}", random_hex()));
    fs::create_dir(&fixture).expect("fresh fixture");
    let fixture = fixture.canonicalize().expect("resolved fixture");
    assert_eq!(fixture.parent(), Some(approved.as_path()));
    println!("F2 isolated fixture retained: {}", fixture.display());
    let file_root = fixture.join("files");
    fs::create_dir(&file_root).expect("synthetic file root");
    let file_root = file_root.canonicalize().expect("resolved synthetic root");
    assert_eq!(file_root.parent(), Some(fixture.as_path()));
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .expect("runtime");
    let cluster = fixture.join("cluster");
    let credential =
        BootstrapCredential::from_secret("f".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("isolated cluster");
    let mut postgres =
        PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    postgres.start().expect("start isolated postgres");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let key = WorkspaceDatabaseKey::new(random_hex()).expect("fresh database key");
        let target = DatabaseTarget::workspace(&key);
        let catalog = postgres.database_catalog().expect("catalog");
        catalog
            .ensure_workspace_database(&key)
            .expect("personal module database");
        catalog
            .apply_migrations(&target, &local_files_migration_set().expect("migration"))
            .expect("apply module migration");
        let mut effect_client = catalog.connect(&target).expect("effect connection");
        let effect_tag = format!("f2-native-effects-{}", random_hex());
        effect_client
            .query_one(
                "SELECT set_config('application_name',$1,false)",
                &[&effect_tag],
            )
            .expect("unique fixture effect session");
        let effect_row = effect_client
            .query_one("SELECT pg_backend_pid(),current_database()", &[])
            .expect("exact fixture effect identity");
        let effect_pid: i32 = effect_row.get(0);
        let effect_database: String = effect_row.get(1);
        let store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("intent connection"),
            effect_client,
        ));
        let authorization = Arc::new(OwnerAuthorization::default());
        let host = LocalFileHostBinding {
            owner_person_id: "fixture-owner".into(),
            personal_workspace_id: "fixture".into(),
            shared_server_workspace_id: Some("fixture-shared".into()),
        };
        let manager = Arc::new(
            LocalFileManager::new(store.clone(), authorization.clone(), host.clone())
                .expect("actual host binding"),
        );
        let owner = TrustedFileActor::LocalOwner {
            owner_id: "fixture-owner".into(),
            personal_workspace_id: "fixture".into(),
            device_id: "fixture-device".into(),
        };
        let wrong_owner = TrustedFileActor::LocalOwner {
            owner_id: "different-owner".into(),
            personal_workspace_id: "fixture".into(),
            device_id: "fixture-device".into(),
        };
        let wrong_workspace = TrustedFileActor::LocalOwner {
            owner_id: "fixture-owner".into(),
            personal_workspace_id: "wrong-workspace".into(),
            device_id: "fixture-device".into(),
        };
        assert_eq!(
            manager.known_root_views(&wrong_owner),
            Err(FileError::Denied)
        );
        assert_eq!(
            manager.known_root_views(&wrong_workspace),
            Err(FileError::Denied)
        );
        let connected_source = ConnectedRoot {
            path: file_root.clone(),
            source: file_root.as_os_str().into(),
            label: "Synthetic fixture".into(),
            network: false,
        };
        let root = manager
            .configure_root(
                &owner,
                "initial-root",
                "fixture-root",
                &connected_source,
                false,
                None,
                false,
            )
            .expect("unpublished root does not initialize server");
        assert_eq!(root.security_generation, 1);
        manager
            .configure_private_control(&owner, "initial-private", "fixture-root")
            .expect("new owner-only private control");
        assert!(matches!(
            manager.configure_root(
                &owner,
                "alias-refused",
                "same-volume-alias",
                &connected_source,
                false,
                None,
                false
            ),
            Err(FileError::Unavailable)
        ));
        let mut connection = catalog
            .connect(&target)
            .expect("fixture evidence connection");
        let root_view = manager
            .enter_root(&owner, "fixture-root", 1)
            .expect("owner enter");
        let capabilities = manager
            .known_root_views(&owner)
            .expect("catalog without opening roots");
        assert_eq!(capabilities.len(), 1);
        assert_eq!(
            capabilities[0].availability,
            LocalFileAvailability::Unchecked
        );
        assert!(
            !capabilities[0]
                .supported_actions
                .contains(&ServerFileAction::ModifyExisting)
        );
        let member = TrustedFileActor::ServerMember {
            workspace_id: "fixture-shared".into(),
            session_id: "session".into(),
            member_id: "member".into(),
            device_id: "other-device".into(),
            connection_epoch: 1,
        };
        assert_eq!(
            manager.enter_root(&member, "fixture-root", 1),
            Err(FileError::Denied)
        );
        let listing = manager
            .list(
                &owner,
                &LocalFileListRequest {
                    directory_ref: root_view.entry_ref.clone(),
                    cursor: None,
                    page_size: 20,
                },
                2,
            )
            .expect("one layer");
        assert!(
            listing.entries.is_empty(),
            "private control is never exposed"
        );
        assert_eq!(
            manager.list(
                &member,
                &LocalFileListRequest {
                    directory_ref: root_view.entry_ref.clone(),
                    cursor: None,
                    page_size: 20
                },
                2
            ),
            Err(FileError::Denied)
        );

        authorization.deny_effect.store(true, Ordering::SeqCst);
        let denied = request(
            "denied-before-native",
            &root_view.entry_ref,
            "not-created.txt",
        );
        assert_eq!(manager.mutate(&owner, &denied, 3), Err(FileError::Denied));
        assert!(
            !file_root.join("not-created.txt").exists(),
            "final fence precedes OS effect"
        );
        authorization.deny_effect.store(false, Ordering::SeqCst);

        authorization
            .fail_after_effect
            .store(true, Ordering::SeqCst);
        let lost_ack = request("independent-db-ack", &root_view.entry_ref, "ack.txt");
        assert_eq!(
            manager.mutate(&owner, &lost_ack, 4),
            Err(FileError::EffectUncertain)
        );
        assert!(file_root.join("ack.txt").exists());
        let durable = manager
            .lookup_effect(&owner, &lost_ack.operation_id)
            .expect("lookup after A1 lease completion failure")
            .expect("receipt");
        assert_eq!(durable.state, LocalFileEffectState::Applied);
        authorization
            .fail_after_effect
            .store(false, Ordering::SeqCst);
        assert_eq!(
            manager
                .mutate(&owner, &lost_ack, 5)
                .expect("ACK retry looks up, never recreates"),
            durable
        );
        let replacement_store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("reopened intent"),
            catalog.connect(&target).expect("reopened effect"),
        ));
        assert!(
            matches!(
                LocalFileManager::new(replacement_store, authorization.clone(), host.clone()),
                Err(FileError::Conflict)
            ),
            "second native owner must not start while first is alive"
        );
        let reopened = LocalFileManager::new(store.clone(), authorization.clone(), host.clone())
            .expect("same owner store, new browse registry");
        assert_eq!(
            reopened
                .lookup_effect(&owner, &lost_ack.operation_id)
                .expect("restart lookup"),
            Some(durable.clone())
        );
        assert_eq!(
            reopened
                .mutate(&owner, &lost_ack, 6)
                .expect("receipt independent of expired in-memory refs"),
            durable
        );

        let conflict = request("same-name-no-truncate", &root_view.entry_ref, "ack.txt");
        assert_eq!(
            manager.mutate(&owner, &conflict, 7),
            Err(FileError::Conflict)
        );
        assert_eq!(
            fs::metadata(file_root.join("ack.txt"))
                .expect("existing file")
                .len(),
            0
        );
        let uncertain = manager
            .lookup_effect(&owner, &conflict.operation_id)
            .expect("uncertain query")
            .expect("intent");
        assert_eq!(uncertain.state, LocalFileEffectState::Rejected);
        assert_eq!(uncertain.failure, Some(LocalFileEffectFailure::Conflict));
        assert_eq!(
            manager.mutate(&owner, &conflict, 8),
            Err(FileError::Conflict)
        );

        let body = b"staged bytes, not JSON";
        let hash: String = Sha256::digest(body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let native = NativeDirectory::open_trusted(&file_root).expect("synthetic source directory");
        let mut seed = native
            .create_file("source.bin")
            .expect("CREATE_NEW real source");
        seed.write_range(0, body).expect("real source bytes");
        drop(seed);
        drop(native);
        let source_page = manager
            .list(
                &owner,
                &LocalFileListRequest {
                    directory_ref: root_view.entry_ref.clone(),
                    cursor: None,
                    page_size: 20,
                },
                9,
            )
            .expect("source opaque reference");
        let source_entry = source_page
            .entries
            .into_iter()
            .find(|entry| entry.display_name == "source.bin")
            .expect("real source");
        let mut source = manager
            .transfer_source(
                &owner,
                &source_entry.entry_ref,
                &source_entry.revision,
                FileTransferLimits {
                    max_chunk_bytes: 4,
                    ..FileTransferLimits::default()
                },
                9,
            )
            .expect("real fixed source port");
        let source_object = source.describe().expect("source object").object;
        assert_eq!(
            source.read_chunk(&source_object, 0, 5),
            Err(CoreError::LimitExceeded)
        );
        let mut sink = manager
            .prepare_transfer_sink(
                &owner,
                &root_view.entry_ref,
                "upload.bin",
                None,
                "upload-01",
                body.len() as u64,
                FileTransferLimits {
                    max_chunk_bytes: 4,
                    ..FileTransferLimits::default()
                },
                9,
            )
            .expect("private stage");
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: "fixture".into(),
                transfer_id: "upload-01".into(),
                idempotency_key: "upload-01".into(),
            },
            direction: TransferDirection::Upload,
            source: source.describe().expect("real source descriptor").object,
            sink: sink.sink_object().clone(),
            total_bytes: body.len() as u64,
            chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(hash.clone()),
        };
        let mut oversized = descriptor.clone();
        oversized.chunk_bytes = TRANSFER_CHUNK_BYTES;
        assert_eq!(
            sink.bind_descriptor(&oversized),
            Err(FileError::LimitExceeded)
        );
        let mut unbound_descriptor = descriptor.clone();
        unbound_descriptor.identity.source_id = "unbound-wire-source".into();
        assert_eq!(
            sink.bind_descriptor(&unbound_descriptor),
            Err(FileError::Denied)
        );
        sink.bind_descriptor(&descriptor)
            .expect("bind exact T0 descriptor");
        let staging = sink.staging_id().to_owned();
        let context = AuthenticatedTransferContext {
            source_id: "fixture".into(),
            actor: TransferActor::LocalCaller {
                caller_id: "fixture-owner".into(),
                device_id: "fixture-device".into(),
            },
            session_binding: "local".into(),
            connection_epoch: 1,
        };
        let mut wrong_source = context.clone();
        wrong_source.source_id = "unbound-source".into();
        assert_eq!(
            sink.expected_storage_owner(&descriptor, &wrong_source),
            Err(CoreError::AuthorizationDenied)
        );
        let mut transfer = TransferSession::enqueue(
            descriptor.clone(),
            context.clone(),
            staging,
            1000,
            9,
            CoreLimits::default(),
            &OwnerTransferGuard,
        )
        .expect("actual T0 session");
        transfer.admit(10, &OwnerTransferGuard).expect("admit");
        while transfer
            .transfer_next(11, &OwnerTransferGuard, &mut source, &mut sink)
            .expect("actual native chunks")
        {}
        transfer
            .verify(&hash, 12, &OwnerTransferGuard, &source, &mut sink)
            .expect("whole source/staging integrity");
        let receipt = transfer
            .commit(13, &OwnerTransferGuard, &source, &mut sink)
            .expect("actual T0 accept_receipt after native publish");
        assert_eq!(receipt.status, TransferCommitStatus::Committed);
        assert_eq!(receipt.storage_owner, "fixture-owner");
        assert_ne!(receipt.storage_owner, descriptor.sink.domain);
        assert_eq!(transfer.state(), UnifiedTransferState::Completed);
        assert_eq!(
            sink.lookup_receipt(&descriptor, &context)
                .expect("transfer ACK lookup"),
            Some(receipt.clone())
        );
        drop(sink);
        drop(source);
        assert_eq!(
            reopened
                .lookup_transfer_receipt(&owner, &descriptor, &context)
                .expect("transfer receipt after process reconstruction, stage gone"),
            Some(receipt)
        );
        assert_eq!(
            fs::read(file_root.join("upload.bin")).expect("published bytes"),
            body
        );

        let current = manager
            .enter_root(&owner, "fixture-root", 10)
            .expect("fresh root entry");
        let page = manager
            .list(
                &owner,
                &LocalFileListRequest {
                    directory_ref: current.entry_ref,
                    cursor: None,
                    page_size: 20,
                },
                11,
            )
            .expect("current one layer");
        let upload = page
            .entries
            .into_iter()
            .find(|entry| entry.display_name == "upload.bin")
            .expect("opaque uploaded object");
        assert!(matches!(
            manager.prepare_transfer_sink(
                &owner,
                &root_view.entry_ref,
                "upload.bin",
                Some((&upload.entry_ref, &upload.revision)),
                "overwrite-unproven",
                body.len() as u64,
                FileTransferLimits::default(),
                12
            ),
            Err(FileError::Unavailable)
        ));
        assert_eq!(
            manager
                .read_preview(&owner, &upload.entry_ref, &upload.revision, 65_536, 12)
                .expect("bounded current preview"),
            body
        );
        let remove = LocalFileMutationRequest {
            operation_id: "default-recycle".into(),
            mutation: LocalFileMutation::Delete {
                entry_ref: upload.entry_ref,
                expected_revision: upload.revision,
            },
        };
        let recycled = manager
            .mutate(&owner, &remove, 13)
            .expect("actual recycle, not permanent delete");
        assert!(recycled.recycle_id.is_some());
        assert!(!file_root.join("upload.bin").exists());
        let binding:RootBinding=serde_json::from_value(connection.query_one("SELECT binding_json FROM yichen_local_files.roots WHERE root_id='fixture-root'",&[]).expect("private binding").get(0)).expect("binding");
        use std::os::windows::ffi::OsStringExt;
        let private = binding.private_control.expect("control");
        assert_eq!(
            fs::read(
                file_root
                    .join(std::ffi::OsString::from_wide(&private.name_utf16))
                    .join(recycled.recycle_id.expect("recycle identity"))
            )
            .expect("original bytes retained privately"),
            body
        );

        let changed = manager
            .configure_root(
                &owner,
                "unchanged-root",
                "fixture-root",
                &connected_source,
                false,
                Some(1),
                false,
            )
            .expect("same unpublished root remains generation");
        assert_eq!(changed.security_generation, 1);
        let changed = manager
            .configure_root(
                &owner,
                "publish-root",
                "fixture-root",
                &connected_source,
                true,
                Some(1),
                false,
            )
            .expect("publication changes security generation");
        assert_eq!(changed.security_generation, 2);
        assert!(changed.private_control.is_some());
        assert_eq!(
            manager.read_preview(
                &owner,
                &source_entry.entry_ref,
                &source_entry.revision,
                1,
                15
            ),
            Err(FileError::StaleReference)
        );

        authorization.allow_members.store(true, Ordering::SeqCst);
        let other_device = TrustedFileActor::LocalOwner {
            owner_id: "fixture-owner".into(),
            personal_workspace_id: "fixture".into(),
            device_id: "second-personal-device".into(),
        };
        let member_one = TrustedFileActor::ServerMember {
            workspace_id: "fixture-shared".into(),
            session_id: "member-session-1".into(),
            member_id: "member-1".into(),
            device_id: "member-device-1".into(),
            connection_epoch: 1,
        };
        let member_two = TrustedFileActor::ServerMember {
            workspace_id: "fixture-shared".into(),
            session_id: "member-session-2".into(),
            member_id: "member-2".into(),
            device_id: "member-device-2".into(),
            connection_epoch: 1,
        };
        let denied_member = TrustedFileActor::ServerMember {
            workspace_id: "fixture-shared".into(),
            session_id: "member-session-revoked".into(),
            member_id: "revoked-after-admission".into(),
            device_id: "revoked-device".into(),
            connection_epoch: 1,
        };
        let owner_parent = manager
            .enter_root(&owner, "fixture-root", 20)
            .expect("current owner root");
        let device_parent = manager
            .enter_root(&other_device, "fixture-root", 20)
            .expect("own second-device root");
        let member_parent = manager
            .enter_root(&member_one, "fixture-root", 20)
            .expect("shared member root");
        let member_two_parent = manager
            .enter_root(&member_two, "fixture-root", 20)
            .expect("other user's root");
        let denied_parent = manager
            .enter_root(&denied_member, "fixture-root", 20)
            .expect("member valid at intake");
        let mut foreign_workspace = member_one.clone();
        if let TrustedFileActor::ServerMember { workspace_id, .. } = &mut foreign_workspace {
            *workspace_id = "foreign-server".into();
        }
        assert_eq!(
            manager.enter_root(&foreign_workspace, "fixture-root", 20),
            Err(FileError::Denied)
        );
        assert_eq!(
            manager.mutate(
                &owner,
                &request("invalid-intake", &owner_parent.entry_ref, "bad/name"),
                20
            ),
            Err(FileError::InvalidRequest)
        );

        // The fixture holds one actual effect turn. Admission of later users and
        // devices remains possible without entering any authorization effect lease.
        let first = request(
            "fifo-owner-first",
            &owner_parent.entry_ref,
            "first-wins.txt",
        );
        let second = request(
            "fifo-second-device-conflict",
            &device_parent.entry_ref,
            "first-wins.txt",
        );
        let third = request(
            "fifo-revoked-member",
            &denied_parent.entry_ref,
            "must-not-appear.txt",
        );
        let fourth = request(
            "fifo-other-user-continues",
            &member_two_parent.entry_ref,
            "after-failures.txt",
        );
        let calls_before = authorization.effect_calls.load(Ordering::SeqCst);
        std::thread::scope(|scope| {
            let release = hold_effect_gate(&authorization);
            let first_job = scope.spawn(|| manager.mutate(&owner, &first, 21));
            wait_effect_gate(&authorization);
            let first_seq = wait_accepted(&manager, &owner, &first.operation_id);
            let second_job = scope.spawn(|| manager.mutate(&other_device, &second, 21));
            let second_seq = wait_accepted(&manager, &other_device, &second.operation_id);
            let third_job = scope.spawn(|| manager.mutate(&denied_member, &third, 21));
            let third_seq = wait_accepted(&manager, &denied_member, &third.operation_id);
            let fourth_job = scope.spawn(|| manager.mutate(&member_two, &fourth, 21));
            let fourth_seq = wait_accepted(&manager, &member_two, &fourth.operation_id);
            assert!(first_seq < second_seq && second_seq < third_seq && third_seq < fourth_seq);
            assert_eq!(
                authorization.effect_calls.load(Ordering::SeqCst),
                calls_before + 1
            );
            *authorization
                .denied_member
                .lock()
                .expect("revoke exact fixture member") = Some("revoked-after-admission".into());
            drop(release);
            assert_eq!(
                first_job
                    .join()
                    .expect("first job")
                    .expect("first accepted effect")
                    .accepted_sequence,
                Some(first_seq)
            );
            assert_eq!(
                second_job.join().expect("second job"),
                Err(FileError::Conflict)
            );
            assert_eq!(
                third_job.join().expect("revoked job"),
                Err(FileError::Denied)
            );
            assert_eq!(
                fourth_job
                    .join()
                    .expect("last job")
                    .expect("failure does not block later user")
                    .accepted_sequence,
                Some(fourth_seq)
            );
        });
        assert_rejected(
            &manager,
            &other_device,
            &second.operation_id,
            LocalFileEffectFailure::Conflict,
        );
        assert_rejected(
            &manager,
            &denied_member,
            &third.operation_id,
            LocalFileEffectFailure::Denied,
        );
        assert!(!file_root.join("must-not-appear.txt").exists());
        let calls_after = authorization.effect_calls.load(Ordering::SeqCst);
        assert_eq!(
            manager.mutate(&other_device, &second, 22),
            Err(FileError::Conflict)
        );
        assert_eq!(
            authorization.effect_calls.load(Ordering::SeqCst),
            calls_after,
            "idempotent refusal does not re-enter native work"
        );
        assert_eq!(
            manager.mutate(
                &owner,
                &request(
                    &first.operation_id,
                    &owner_parent.entry_ref,
                    "different-payload.txt"
                ),
                22
            ),
            Err(FileError::Conflict)
        );

        // Both removal requests were valid before the first turn. The latter
        // observes the current entity, terminates NotFound, and releases its turn.
        let owner_file = list_entry(&manager, &owner, &owner_parent, "first-wins.txt", 23);
        let member_file = list_entry(&manager, &member_one, &member_parent, "first-wins.txt", 23);
        let remove_first = LocalFileMutationRequest {
            operation_id: "fifo-remove-first".into(),
            mutation: LocalFileMutation::Delete {
                entry_ref: owner_file.entry_ref,
                expected_revision: owner_file.revision,
            },
        };
        let remove_stale = LocalFileMutationRequest {
            operation_id: "fifo-remove-after-removed".into(),
            mutation: LocalFileMutation::Delete {
                entry_ref: member_file.entry_ref,
                expected_revision: member_file.revision,
            },
        };
        let after_remove = request(
            "fifo-after-notfound",
            &device_parent.entry_ref,
            "after-notfound.txt",
        );
        std::thread::scope(|scope| {
            let release = hold_effect_gate(&authorization);
            let first_job = scope.spawn(|| manager.mutate(&owner, &remove_first, 24));
            wait_effect_gate(&authorization);
            let second_job = scope.spawn(|| manager.mutate(&member_one, &remove_stale, 24));
            let second_seq = wait_accepted(&manager, &member_one, &remove_stale.operation_id);
            let third_job = scope.spawn(|| manager.mutate(&other_device, &after_remove, 24));
            assert!(
                wait_accepted(&manager, &other_device, &after_remove.operation_id) > second_seq
            );
            drop(release);
            first_job
                .join()
                .expect("first removal")
                .expect("recycled entity");
            assert_eq!(
                second_job.join().expect("later removal"),
                Err(FileError::NotFound)
            );
            third_job
                .join()
                .expect("after NotFound")
                .expect("later effect continues");
        });
        assert_rejected(
            &manager,
            &member_one,
            &remove_stale.operation_id,
            LocalFileEffectFailure::NotFound,
        );

        // Replacing a synthetic file with another entity preserves the old
        // reference's identity: it must not authorize deleting the replacement.
        manager
            .mutate(
                &owner,
                &request("stale-entity-seed", &owner_parent.entry_ref, "replaced.txt"),
                25,
            )
            .expect("stale fixture seed");
        let old_entity = list_entry(&manager, &owner, &owner_parent, "replaced.txt", 25);
        fs::rename(
            file_root.join("replaced.txt"),
            file_root.join("retained-old-entity.txt"),
        )
        .expect("synthetic external rename");
        fs::write(file_root.join("replaced.txt"), b"replacement bytes")
            .expect("different synthetic entity");
        let stale_entity = LocalFileMutationRequest {
            operation_id: "stale-replacement-refused".into(),
            mutation: LocalFileMutation::Delete {
                entry_ref: old_entity.entry_ref,
                expected_revision: old_entity.revision,
            },
        };
        assert_eq!(
            manager.mutate(&owner, &stale_entity, 26),
            Err(FileError::StaleReference)
        );
        assert_rejected(
            &manager,
            &owner,
            &stale_entity.operation_id,
            LocalFileEffectFailure::StaleReference,
        );
        assert_eq!(
            fs::read(file_root.join("replaced.txt")).expect("replacement survived"),
            b"replacement bytes"
        );
        manager
            .mutate(
                &owner,
                &request(
                    "after-stale-ref",
                    &owner_parent.entry_ref,
                    "after-stale.txt",
                ),
                26,
            )
            .expect("later effect after stale reference");

        // A shared descriptor namespace never becomes the storage owner. An
        // incomplete byte upload does not enter, let alone retain, an effect turn.
        let member_source = list_entry(&manager, &member_one, &member_parent, "source.bin", 27);
        let mut shared_source = manager
            .transfer_source(
                &member_one,
                &member_source.entry_ref,
                &member_source.revision,
                FileTransferLimits::default(),
                27,
            )
            .expect("actual shared source");
        let mut shared_sink = manager
            .prepare_transfer_sink(
                &member_one,
                &member_parent.entry_ref,
                "shared-upload.bin",
                None,
                "shared-upload-01",
                body.len() as u64,
                FileTransferLimits::default(),
                27,
            )
            .expect("actual shared stage");
        let shared_descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: "fixture-shared".into(),
                transfer_id: "shared-upload-01".into(),
                idempotency_key: "shared-upload-01".into(),
            },
            direction: TransferDirection::Upload,
            source: shared_source
                .describe()
                .expect("shared source identity")
                .object,
            sink: shared_sink.sink_object().clone(),
            total_bytes: body.len() as u64,
            chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(hash.clone()),
        };
        shared_sink
            .bind_descriptor(&shared_descriptor)
            .expect("shared descriptor binding");
        let shared_context = AuthenticatedTransferContext {
            source_id: "fixture-shared".into(),
            actor: TransferActor::ServerMember {
                member_id: "member-1".into(),
                device_id: "member-device-1".into(),
            },
            session_binding: "member-session-1".into(),
            connection_epoch: 1,
        };
        assert_eq!(
            shared_sink
                .expected_storage_owner(&shared_descriptor, &shared_context)
                .expect("trusted expected host owner"),
            "fixture-owner"
        );
        let mut wrong_session = shared_context.clone();
        wrong_session.session_binding = "another-session".into();
        assert_eq!(
            shared_sink.expected_storage_owner(&shared_descriptor, &wrong_session),
            Err(CoreError::AuthorizationDenied)
        );
        assert!(
            manager
                .lookup_effect(&member_one, "shared-upload-01")
                .expect("stage is not admitted")
                .is_none()
        );
        manager
            .mutate(
                &other_device,
                &request(
                    "during-incomplete-upload",
                    &device_parent.entry_ref,
                    "upload-did-not-block.txt",
                ),
                28,
            )
            .expect("unfinished bytes hold no effect queue turn");
        let mut shared_transfer = TransferSession::enqueue(
            shared_descriptor.clone(),
            shared_context.clone(),
            shared_sink.staging_id().into(),
            1000,
            27,
            CoreLimits::default(),
            &SharedTransferGuard,
        )
        .expect("real shared T0 session");
        shared_transfer
            .admit(28, &SharedTransferGuard)
            .expect("shared admission");
        while shared_transfer
            .transfer_next(
                29,
                &SharedTransferGuard,
                &mut shared_source,
                &mut shared_sink,
            )
            .expect("real shared chunks")
        {}
        shared_transfer
            .verify(
                &hash,
                30,
                &SharedTransferGuard,
                &shared_source,
                &mut shared_sink,
            )
            .expect("shared whole-object verification");
        let shared_receipt = shared_transfer
            .commit(31, &SharedTransferGuard, &shared_source, &mut shared_sink)
            .expect("shared native commit through T0");
        assert_eq!(shared_receipt.storage_owner, "fixture-owner");
        assert_ne!(
            shared_receipt.storage_owner,
            shared_descriptor.identity.source_id
        );
        assert!(
            manager
                .lookup_effect(&member_one, "shared-upload-01")
                .expect("completed commit was sequenced")
                .expect("commit effect")
                .accepted_sequence
                .is_some()
        );
        assert_eq!(
            fs::read(file_root.join("shared-upload.bin")).expect("shared published bytes"),
            body
        );
        drop(shared_sink);
        drop(shared_source);

        // Publication and its generation advance share exactly the same intake
        // order. A queued member item cannot reuse its previous publication.
        let before_publication = request(
            "before-unpublish",
            &owner_parent.entry_ref,
            "before-unpublish.txt",
        );
        let after_publication = request(
            "queued-before-unpublish",
            &member_parent.entry_ref,
            "must-not-publish-after-unshare.txt",
        );
        std::thread::scope(|scope| {
            let release = hold_effect_gate(&authorization);
            let first_job = scope.spawn(|| manager.mutate(&owner, &before_publication, 31));
            wait_effect_gate(&authorization);
            let root_job = scope.spawn(|| {
                manager.configure_root(
                    &owner,
                    "ordered-unpublish",
                    "fixture-root",
                    &connected_source,
                    false,
                    Some(2),
                    false,
                )
            });
            let root_seq = wait_accepted(&manager, &owner, "ordered-unpublish");
            let member_job = scope.spawn(|| manager.mutate(&member_one, &after_publication, 31));
            assert!(
                wait_accepted(&manager, &member_one, &after_publication.operation_id) > root_seq
            );
            assert_eq!(
                manager
                    .known_root_views(&owner)
                    .expect("catalog while queued")[0]
                    .security_generation,
                2
            );
            drop(release);
            first_job
                .join()
                .expect("effect before root change")
                .expect("earlier effect applied");
            assert_eq!(
                root_job
                    .join()
                    .expect("ordered publication change")
                    .expect("owner unpublish")
                    .security_generation,
                3
            );
            assert_eq!(
                member_job.join().expect("member after publication change"),
                Err(FileError::StaleReference)
            );
        });
        assert_rejected(
            &manager,
            &member_one,
            &after_publication.operation_id,
            LocalFileEffectFailure::StaleReference,
        );
        assert!(
            !file_root
                .join("must-not-publish-after-unshare.txt")
                .exists()
        );
        assert_eq!(
            manager.enter_root(&member_one, "fixture-root", 32),
            Err(FileError::Denied)
        );
        manager
            .configure_root(
                &owner,
                "ordered-republish",
                "fixture-root",
                &connected_source,
                true,
                Some(3),
                false,
            )
            .expect("explicit owner republish");
        let owner_parent = manager
            .enter_root(&owner, "fixture-root", 32)
            .expect("current generation after publication order");

        // Block only this test's receipt UPDATE after its native CREATE succeeds.
        // Terminate only the exact backend owned by this fresh database/session.
        connection.batch_execute("CREATE FUNCTION yichen_local_files.fixture_receipt_barrier() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='f2-real-db-loss' AND NEW.state='applied' THEN PERFORM pg_advisory_xact_lock(728432346385); END IF; RETURN NEW; END $$; CREATE TRIGGER fixture_receipt_barrier BEFORE UPDATE ON yichen_local_files.effects FOR EACH ROW EXECUTE FUNCTION yichen_local_files.fixture_receipt_barrier();").expect("isolated receipt fault fixture");
        let mut barrier_client = catalog
            .connect(&target)
            .expect("own receipt barrier connection");
        let mut barrier = barrier_client
            .transaction()
            .expect("bounded fixture barrier transaction");
        barrier
            .query_one("SELECT pg_advisory_xact_lock(728432346385)", &[])
            .expect("hold own synthetic barrier");
        let db_loss = request(
            "f2-real-db-loss",
            &owner_parent.entry_ref,
            "db-loss-created.txt",
        );
        let native_job = {
            let manager = manager.clone();
            let owner = owner.clone();
            let request = db_loss.clone();
            std::thread::spawn(move || manager.mutate(&owner, &request, 32))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let rows = connection.query("SELECT wait_event_type,wait_event FROM pg_stat_activity WHERE pid=$1 AND datname=$2 AND application_name=$3", &[&effect_pid, &effect_database, &effect_tag]).expect("exact owned backend wait evidence");
            assert_eq!(rows.len(), 1, "must not terminate an unowned backend");
            if file_root.join("db-loss-created.txt").exists()
                && rows[0].get::<_, Option<String>>(0).as_deref() == Some("Lock")
                && rows[0].get::<_, Option<String>>(1).as_deref() == Some("advisory")
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "native effect never reached held receipt barrier"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pending = manager
            .lookup_effect(&owner, &db_loss.operation_id)
            .expect("native still alive status")
            .expect("durable started intent");
        assert_eq!(
            pending.state,
            LocalFileEffectState::EffectStarted,
            "live native work is pending, not a fabricated failure"
        );
        assert!(pending.failure.is_none());
        let competing = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("competing intent"),
            catalog.connect(&target).expect("competing effect"),
        ));
        assert!(
            matches!(
                LocalFileManager::new(competing, authorization.clone(), host.clone()),
                Err(FileError::Conflict)
            ),
            "blocked native worker retains kernel lifecycle lease"
        );
        let rows = connection.query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid=$1 AND datname=$2 AND application_name=$3", &[&effect_pid, &effect_database, &effect_tag]).expect("terminate only fixture-owned exact backend");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].get::<_, bool>(0));
        barrier.rollback().expect("release own test barrier");
        assert_eq!(
            native_job.join().expect("native worker actually exited"),
            Err(FileError::EffectUncertain)
        );
        let unknown = manager
            .lookup_effect(&owner, &db_loss.operation_id)
            .expect("known native exit, lost DB receipt")
            .expect("unknown durable effect");
        assert_eq!(unknown.state, LocalFileEffectState::ReconcileRequired);
        assert!(unknown.failure.is_none());
        assert_eq!(
            manager.mutate(&owner, &db_loss, 33),
            Err(FileError::EffectUncertain)
        );
        assert_eq!(
            fs::metadata(file_root.join("db-loss-created.txt"))
                .expect("native create survived database rollback")
                .len(),
            0
        );

        // Release every Arc-held native owner before genuine owner reconstruction.
        drop(reopened);
        drop(manager);
        drop(store);
        let restarted_store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&target).expect("recovery intent"),
            catalog.connect(&target).expect("recovery effect"),
        ));
        let restarted = LocalFileManager::new(restarted_store, authorization.clone(), host)
            .expect("fresh owner after native worker exit");
        assert_eq!(
            restarted
                .lookup_effect(&owner, &db_loss.operation_id)
                .expect("unknown recovery lookup"),
            Some(unknown.clone())
        );
        assert_eq!(
            restarted.mutate(&owner, &db_loss, 34),
            Err(FileError::EffectUncertain),
            "started native effect is never blindly replayed"
        );
        let recovered_parent = restarted
            .enter_root(&owner, "fixture-root", 34)
            .expect("actual current entity after recovery");
        let after_unknown = restarted
            .mutate(
                &owner,
                &request(
                    "after-real-unknown",
                    &recovered_parent.entry_ref,
                    "after-unknown.txt",
                ),
                34,
            )
            .expect("later valid effect uses fresh current entity");
        assert!(after_unknown.accepted_sequence > unknown.accepted_sequence);

        println!(
            "F2 evidence: durable FIFO across users/devices; conflict/denied/not_found/stale terminal; shared T0 host owner; actual owned-backend loss retained unknown; reconstruction never replayed"
        );
    }));
    postgres
        .stop(StopReason::UserRequest)
        .expect("always stop isolated cluster");
    if let Err(error) = outcome {
        std::panic::resume_unwind(error)
    }
    // Retain only the explicitly authorized synthetic fixture as test evidence.
}
