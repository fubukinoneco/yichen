#![cfg(windows)]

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
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
#[path = "support/owned_drive_source.rs"]
mod owned_drive_source;

fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    owner(&a.owner_person, "personal-fixture", &a.device)
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

struct FixtureAuthorization {
    denied: AtomicBool,
    allow_member: bool,
}
impl LocalFileAuthorizationPort for FixtureAuthorization {
    fn authorize(
        &self,
        actor: &TrustedFileActor,
        _: &FileAuthorizationTarget,
        _: ServerFileAction,
    ) -> Result<FileAuthorizationStamp, FileError> {
        if self.denied.load(Ordering::SeqCst) || (!actor.is_local_owner() && !self.allow_member) {
            return Err(FileError::Denied);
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
        for (target, action, expected) in checks {
            if self.authorize(actor, target, *action)? != *expected {
                return Err(FileError::Denied);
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
}

struct FixtureSourceGuard {
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
    revoked: AtomicBool,
    points: Mutex<Vec<AuthorizationPoint>>,
}
impl AuthorizationGuard for FixtureSourceGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if self.revoked.load(Ordering::SeqCst) {
            return Err(CoreError::Revoked);
        }
        if context != &self.context || descriptor != &self.descriptor {
            return Err(CoreError::AuthorizationDenied);
        }
        self.points.lock().expect("fixture points").push(point);
        Ok(())
    }
}
fn guard(
    context: &AuthenticatedTransferContext,
    descriptor: &UnifiedTransferDescriptor,
) -> Arc<FixtureSourceGuard> {
    Arc::new(FixtureSourceGuard {
        context: context.clone(),
        descriptor: descriptor.clone(),
        revoked: AtomicBool::new(false),
        points: Mutex::new(Vec::new()),
    })
}
fn unique() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("unique fixture");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn owner(person: &str, workspace: &str, device: &str) -> TrustedFileActor {
    TrustedFileActor::LocalOwner {
        owner_id: person.into(),
        personal_workspace_id: workspace.into(),
        device_id: device.into(),
    }
}

#[test]
#[ignore = "requires isolated prepared PostgreSQL; only new synthetic NTFS fixtures"]
fn download_receiver_keeps_source_actor_and_local_storage_authority_separate() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .canonicalize()
        .expect("workspace");
    let fixture = fixture::Fixture::for_download_receiver();
    let source_files = fixture.files.clone();
    let receiver_files = owned_drive_source::create_files(&workspace, &format!("download-sink-{}", unique()));
    let body: Vec<u8> = (0..16_387).map(|index| (index % 251) as u8).collect();
    fs::write(source_files.join("source.bin"), &body).expect("owned source bytes");
    let hash: String = Sha256::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = fixture.postgres.database_catalog().expect("fixture catalog");
        let key = WorkspaceDatabaseKey::new(unique()).expect("unique receiver database");
        catalog.ensure_workspace_database(&key).unwrap();
        let receiver_database = DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&receiver_database, &local_files_migration_set().unwrap()).unwrap();
        let receiver_authorization = Arc::new(FixtureAuthorization {
            denied: AtomicBool::new(false),
            allow_member: false,
        });
        let source_manager = Arc::new(
            LocalFileManager::new_with_worker(
                fixture.store(), fixture.authorization.clone(), fixture.binding(),
                FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("matching normal worker"))),
            )
            .expect("real source owner lease"),
        );
        let receiver_store = Arc::new(PostgresLocalFileStore::new(
            catalog.connect(&receiver_database).expect("receiver intents"),
            catalog.connect(&receiver_database).expect("receiver effects"),
        ));
        let receiver_manager = Arc::new(
            LocalFileManager::new(
                receiver_store.clone(),
                receiver_authorization.clone(),
                LocalFileHostBinding {
                    owner_person_id: "visitor-owner".into(),
                    personal_workspace_id: "visitor-personal".into(),
                    shared_server_workspace_id: None,
                },
            )
            .expect("separate receiver owner lease"),
        );
        *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&source_manager);
        let source_owner = local_actor(&fixture.authorization);
        let local_owner = owner("visitor-owner", "visitor-personal", &fixture.authorization.device);
        let (_, source_directory) = fixture.enter_legal_files(&source_manager, &source_owner, Some("source-private"), 1000);
        let binding = source_manager.register_directory_binding(&source_owner, &LocalFileDirectoryBindingRequest {
            operation_id: "source-directory-binding".into(), directory_ref: source_directory.entry_ref,
            expected_revision: source_directory.revision, display_name: "Receiver source files".into()
        }, 1004).unwrap();
        assert_eq!(binding.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
        let target = binding.target.unwrap();
        fixture.authorization.set_member_policy(ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
            ServerFileAuthorizationRule { rule_id: "receiver-source".into(), root_id: target.root_id.clone(),
                root_security_generation: target.root_security_generation, definition_version: target.definition_version,
                directory_anchor: target.directory_anchor.clone(), include_descendants: true,
                allow: vec![ServerFileAction::List, ServerFileAction::Download], deny: vec![] }
        ] }, "receiver-source-policy");
        let (_, destination) = owned_drive_source::enter_files(&receiver_manager, &local_owner, &workspace,
            &receiver_files, Some("receiver-private"), 1000);
        let member = TrustedFileActor::ServerMember {
            workspace_id: fixture.authorization.workspace.clone(),
            session_id: "4".repeat(32),
            member_id: fixture.authorization.member.clone(),
            device_id: fixture.authorization.device.clone(),
            connection_epoch: 1,
        };
        let source_parent = source_manager
            .enter_published_directory(&member, &target.directory_anchor, 1)
            .expect("source grant");
        let entry = source_manager
            .list(
                &member,
                &LocalFileListRequest {
                    directory_ref: source_parent.entry_ref,
                    cursor: None,
                    page_size: 20,
                },
                2,
            )
            .expect("source one layer")
            .entries
            .into_iter()
            .find(|entry| entry.display_name == "source.bin")
            .expect("source opaque ref");
        let mut source = source_manager
            .transfer_source(
                &member,
                &entry.entry_ref,
                &entry.revision,
                FileTransferLimits::default(),
                3,
            )
            .expect("fixed real member source handle");
        let mut sink = receiver_manager
            .prepare_download_receiver(
                &local_owner,
                &destination.entry_ref,
                "download.bin",
                None,
                "canonical-download-op",
                body.len() as u64,
                FileTransferLimits::default(),
                2,
            )
            .expect("local owner staging, not member authority");
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: fixture.authorization.workspace.clone(),
                transfer_id: "original-source-task".into(),
                idempotency_key: "canonical-download-op".into(),
            },
            direction: TransferDirection::Download,
            source: source.describe().expect("fixed source").object,
            sink: sink.sink_object().clone(),
            total_bytes: body.len() as u64,
            chunk_bytes: 4096,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(hash.clone()),
        };
        let context = AuthenticatedTransferContext {
            source_id: descriptor.identity.source_id.clone(),
            actor: TransferActor::ServerMember {
                member_id: fixture.authorization.member.clone(),
                device_id: fixture.authorization.device.clone(),
            },
            session_binding: "4".repeat(32),
            connection_epoch: 1,
        };
        let original_guard = guard(&context, &descriptor);
        assert_eq!(sink.bind_descriptor(&descriptor), Err(FileError::Denied));
        let mut foreign_device = context.clone();
        foreign_device.actor = TransferActor::ServerMember {
            member_id: fixture.authorization.member.clone(),
            device_id: "not-this-receiver-device".into(),
        };
        assert_eq!(
            sink.bind_download_descriptor(
                &descriptor,
                &foreign_device,
                guard(&foreign_device, &descriptor)
            ),
            Err(FileError::Denied)
        );
        let mut wrong_sink = descriptor.clone();
        wrong_sink.sink.object_id = "wire-chosen-local-object".into();
        assert_eq!(
            sink.bind_download_descriptor(&wrong_sink, &context, guard(&context, &wrong_sink)),
            Err(FileError::Conflict)
        );
        sink.bind_download_descriptor(&descriptor, &context, original_guard.clone())
            .expect("trusted source + independent local destination");
        assert_eq!(
            sink.expected_storage_owner(&descriptor, &context)
                .expect("actual owner"),
            "visitor-owner"
        );
        let staging = sink.staging_id().to_owned();
        original_guard.revoked.store(true, Ordering::SeqCst);
        assert_eq!(
            sink.write_chunk(&descriptor, &staging, 0, &body[..4096]),
            Err(CoreError::AuthorizationDenied)
        );
        original_guard.revoked.store(false, Ordering::SeqCst);
        receiver_authorization.denied.store(true, Ordering::SeqCst);
        assert_eq!(
            sink.write_chunk(&descriptor, &staging, 0, &body[..4096]),
            Err(CoreError::AuthorizationDenied)
        );
        receiver_authorization.denied.store(false, Ordering::SeqCst);
        sink.write_chunk(&descriptor, &staging, 0, &body[..4096])
            .expect("bounded private bytes");
        assert!(
            !receiver_files.join("download.bin").exists(),
            "sent bytes are not published completion"
        );
        let mut evidence = catalog.connect(&receiver_database).expect("receiver evidence");
        assert_eq!(evidence.query_one("SELECT count(*) FROM yichen_local_files.effect_queue WHERE operation_id='canonical-download-op'", &[])
            .expect("no effect while uploading").get::<_, i64>(0), 0);
        drop(sink);
        assert!(matches!(
            receiver_manager.resume_transfer_sink(&local_owner, &staging, &descriptor),
            Err(FileError::Denied)
        ));
        let mut changed_actor = context.clone();
        changed_actor.actor = TransferActor::ServerMember {
            member_id: "other-member".into(),
            device_id: fixture.authorization.device.clone(),
        };
        assert!(matches!(
            receiver_manager.resume_download_receiver(
                &local_owner,
                &staging,
                &descriptor,
                &changed_actor,
                guard(&changed_actor, &descriptor)
            ),
            Err(FileError::Denied)
        ));
        let mut renewed = context.clone();
        renewed.session_binding = "source-session-2".into();
        renewed.connection_epoch = 2;
        let renewed_guard = guard(&renewed, &descriptor);
        let mut sink = receiver_manager
            .resume_download_receiver(
                &local_owner,
                &staging,
                &descriptor,
                &renewed,
                renewed_guard.clone(),
            )
            .expect("renewed session, immutable source actor/task");
        assert_eq!(
            sink.expected_storage_owner(&descriptor, &context),
            Err(CoreError::AuthorizationDenied)
        );
        let mut transfer = TransferSession::enqueue(
            descriptor.clone(),
            renewed.clone(),
            staging.clone(),
            1000,
            4,
            CoreLimits::default(),
            renewed_guard.as_ref(),
        )
        .expect("one source task context");
        transfer.admit(5, renewed_guard.as_ref()).expect("T0 admit");
        while transfer
            .transfer_next(6, renewed_guard.as_ref(), &mut source, &mut sink)
            .expect("actual native chunks")
        {}
        transfer
            .verify(&hash, 7, renewed_guard.as_ref(), &source, &mut sink)
            .expect("whole file before effect queue");
        let receipt = transfer
            .commit(8, renewed_guard.as_ref(), &source, &mut sink)
            .expect("real local commit");
        assert_eq!(receipt.actor, renewed.actor);
        assert_eq!(receipt.storage_owner, "visitor-owner");
        assert_eq!(receipt.identity, descriptor.identity);
        assert_eq!(receipt.sha256, hash);
        assert_eq!(
            fs::read(receiver_files.join("download.bin")).expect("actual disk bytes"),
            body
        );
        assert_eq!(transfer.state(), UnifiedTransferState::Completed);
        assert_eq!(
            sink.lookup_receipt(&descriptor, &renewed)
                .expect("sink receipt"),
            Some(receipt.clone())
        );
        drop(sink);
        assert_eq!(
            receiver_manager
                .lookup_download_receipt(
                    &local_owner,
                    &staging,
                    &descriptor,
                    &renewed,
                    renewed_guard.as_ref()
                )
                .expect("receipt without reopening moved stage"),
            Some(receipt.clone())
        );
        assert!(
            matches!(
                receiver_manager.resume_download_receiver(
                    &local_owner,
                    &staging,
                    &descriptor,
                    &renewed,
                    renewed_guard.clone()
                ),
                Err(FileError::NotFound)
            ),
            "published stage is no longer a staging path"
        );
        assert_eq!(
            receiver_manager.lookup_download_receipt(
                &local_owner,
                &staging,
                &descriptor,
                &changed_actor,
                guard(&changed_actor, &descriptor).as_ref()
            ),
            Err(FileError::Denied)
        );
        renewed_guard.revoked.store(true, Ordering::SeqCst);
        assert_eq!(
            receiver_manager.lookup_download_receipt(
                &local_owner,
                &staging,
                &descriptor,
                &renewed,
                renewed_guard.as_ref()
            ),
            Err(FileError::Denied)
        );
        renewed_guard.revoked.store(false, Ordering::SeqCst);
        let mut another_device = local_owner.clone();
        if let TrustedFileActor::LocalOwner { device_id, .. } = &mut another_device {
            *device_id = "another-device".into();
        }
        assert_eq!(
            receiver_manager.lookup_download_receipt(
                &another_device,
                &staging,
                &descriptor,
                &renewed,
                renewed_guard.as_ref()
            ),
            Err(FileError::Denied)
        );
        assert_eq!(
            receiver_manager.lookup_transfer_receipt(&local_owner, &descriptor, &renewed),
            Err(FileError::Denied)
        );
        let calls = renewed_guard.points.lock().expect("points");
        for required in [
            AuthorizationPoint::Resume,
            AuthorizationPoint::WriteStaging,
            AuthorizationPoint::Verify,
            AuthorizationPoint::Commit,
            AuthorizationPoint::RecoverReceipt,
        ] {
            assert!(
                calls.contains(&required),
                "missing current source check {required:?}"
            );
        }
        // No receiver signature is fabricated here; T2 owns authenticated device signing.
    }));
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
