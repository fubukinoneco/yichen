//! Local owner maintenance tests. Native bodies use the original receiver with
//! synthetic Host acceptance, never an asserted authenticated Host/UI pass.
use std::{collections::BTreeMap, path::PathBuf, sync::{Arc, Mutex}};
use yichen_contracts::{RemoteAuthenticatedSessionKind, TransferActor, TransferCommitStatus,
    UnifiedTransferIdentity, REMOTE_AUTH_SESSION_SCHEMA_VERSION};
use yichen_identity::{FormalIdentityPackageService, KdfParameters, ProtectedSecretRef, ProtectedSecretStore,
    ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes, SecretInput};
use yichen_interconnect::client::{AccountGrantStore, random_hex, unix_time_ms};
use super::*;

#[derive(Default)]
struct MemorySecrets(Mutex<BTreeMap<String, Vec<u8>>>);
impl ProtectedSecretStore for MemorySecrets {
    fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().unwrap();
        if values.contains_key(reference.as_str()) { return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists)); }
        values.insert(reference.as_str().into(), secret.expose().to_vec()); Ok(())
    }
    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        self.0.lock().unwrap().get(reference.as_str()).cloned().and_then(|value| SecretBytes::from_bytes(value).ok())
            .ok_or(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().remove(reference.as_str()); Ok(())
    }
}
impl AccountGrantStore for MemorySecrets {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        Ok(self.0.lock().unwrap().get(reference.as_str()).cloned().map(|value| SecretBytes::from_bytes(value).unwrap()))
    }
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        self.0.lock().unwrap().insert(reference.as_str().into(), secret.expose().to_vec()); Ok(())
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        self.0.lock().unwrap().remove(reference.as_str()); Ok(())
    }
}

struct OwnerFixture { client: RemoteClient, port: NativeCacheFiles, root: PathBuf }
impl Drop for OwnerFixture {
    fn drop(&mut self) { self.client.shutdown().expect("fixture owner releases its native worker"); }
}
fn owner_fixture(executable: PathBuf) -> OwnerFixture {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let root = workspace.join(".validation").join(format!("thin-pixel-cache-owner-{}", random_hex::<16>().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    let store = Arc::new(MemorySecrets::default());
    let client = RemoteClient::with_stores(&root, store.clone(), store).unwrap();
    let password = || SecretInput::from_utf8("owned-synthetic-cache-123".into()).unwrap();
    let packages = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
        memory_kib: 19_456, iterations: 1, parallelism: 1 }).unwrap();
    let mut created = packages.create_at_path(&root.join("owner.yid"), "owned.cache", "Synthetic Cache Owner",
        &password(), unix_time_ms().unwrap()).unwrap();
    created.confirm_backup();
    client.import_identity(&client.snapshot().unwrap().scope_epoch, &root.join("owner.yid"),
        "owned.cache", password(), "Owned Cache Test Device").unwrap();
    let scope = {
        let inner = client.core.inner.lock().unwrap();
        Scope { epoch: inner.epoch.clone(), material: inner.identity.as_ref().unwrap().clone(),
            workspace_id: "a".repeat(32), source_revision: "b".repeat(32) }
    };
    let now = unix_time_ms().unwrap();
    let session = RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: "c".repeat(32), kind: RemoteAuthenticatedSessionKind::ServerMember, server_id: Some("d".repeat(32)),
        workspace_id: scope.workspace_id.clone(), person_id: client.binding(&scope).person_id.into(),
        device_id: client.binding(&scope).device_id.into(), member_id: Some("e".repeat(32)),
        granted_capabilities: vec!["workspace.read".into()], policy_generation: 1, created_at_unix_ms: now,
        idle_expires_at_unix_ms: now + 60_000, expires_at_unix_ms: now + 60_000 };
    #[cfg(windows)]
    let config = NativeFileConfig::production(executable);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let config = { let _ = executable; NativeFileConfig };
    let port = NativeCacheFiles { core: Arc::downgrade(&client.core), scope, session, config, manifest: Mutex::default() };
    OwnerFixture { client, port, root }
}

#[test]
fn maintenance_uses_the_exact_personal_owner_without_reestablishing_offline_display_authority() {
    let fixture = owner_fixture(std::env::temp_dir().join("not-started-cache-unit-worker.exe"));
    assert!(fixture.client.snapshot().unwrap().sources.is_empty(), "no remote source or session is admitted");
    fixture.port.current_storage_owner().unwrap();
    assert!(fixture.port.current().is_err(), "local maintenance is not a display capability");
    let original_epoch = fixture.port.scope.epoch.clone();
    fixture.client.core.inner.lock().unwrap().epoch = "f".repeat(32);
    assert_eq!(fixture.port.current_storage_owner().err().unwrap().code(), "remote.request_context_changed");
    fixture.client.core.inner.lock().unwrap().epoch = original_epoch.clone();
    fixture.client.lock_identity(&original_epoch).unwrap();
    let password = || SecretInput::from_utf8("owned-synthetic-cache-123".into()).unwrap();
    let packages = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
        memory_kib: 19_456, iterations: 1, parallelism: 1 }).unwrap();
    let mut created = packages.create_at_path(&fixture.root.join("another-owner.yid"), "owned.other.cache",
        "Another Synthetic Owner", &password(), unix_time_ms().unwrap()).unwrap();
    created.confirm_backup();
    fixture.client.import_identity(&fixture.client.snapshot().unwrap().scope_epoch, &fixture.root.join("another-owner.yid"),
        "owned.other.cache", password(), "Another Owned Cache Device").unwrap();
    // Even a coincident epoch cannot rebind the old exact identity material.
    fixture.client.core.inner.lock().unwrap().epoch = original_epoch;
    assert_eq!(fixture.port.current_storage_owner().err().unwrap().code(), "remote.request_context_changed");
}

#[test]
fn maintenance_recovery_tuple_is_historical_and_foreign_owner_or_nonappearance_claims_are_refused() {
    let sha = "1".repeat(64);
    let source = TransferObjectRef { domain: "pixel.appearance".into(), object_id: "appearance-original".into(),
        version: sha.clone(), binding_generation: 1 };
    let receipt = TransferCommitReceipt { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: "old-offline-source".into(), transfer_id: "original-transfer".into(), idempotency_key: "original-operation".into() },
        status: TransferCommitStatus::Committed, object: TransferObjectRef { domain: "system.local_file_manager".into(),
            object_id: "original-cache-destination".into(), version: "2".repeat(64), binding_generation: 1 },
        storage_owner: "original-personal-owner".into(), actor: TransferActor::ServerMember {
            member_id: "old-member".into(), device_id: "old-device".into() }, size_bytes: 1,
        sha256: sha.clone(), receipt_id: "original-receipt".into() };
    let record_id = "3".repeat(64);
    let fingerprint = "4".repeat(64);
    let request = CompletedCacheRequest { record_id: &record_id, receipt: &receipt,
        entity_fingerprint: &fingerprint, source: &source, total_bytes: 1, sha256: &sha };
    let owner = owned_cache_record_owner(&request, "original-personal-owner").unwrap();
    assert_eq!(owner.source_id, "old-offline-source"); assert_eq!(owner.actor, &receipt.actor);
    assert_eq!(owner.storage_owner, "original-personal-owner");
    assert_eq!(owned_cache_record_owner(&request, "another-person").err().unwrap().code(), "transfer.conflict");
    let wrong_source = TransferObjectRef { domain: "system.local_file_manager".into(), ..source.clone() };
    assert!(owned_cache_record_owner(&CompletedCacheRequest { source: &wrong_source, ..request }, "original-personal-owner").is_err());
    let wrong_receipt = TransferCommitReceipt { actor: TransferActor::TrustedDevice {
        owner_id: "original-personal-owner".into(), device_id: "old-device".into() }, ..receipt.clone() };
    assert!(owned_cache_record_owner(&CompletedCacheRequest { receipt: &wrong_receipt, ..request }, "original-personal-owner").is_err());
    assert!(owned_cache_record_owner(&CompletedCacheRequest { total_bytes: 0, ..request }, "original-personal-owner").is_err());
}

#[cfg(windows)]
#[test]
#[ignore = "requires the prepared production worker and the serialized native slot"]
fn owned_offline_appearance_cache_retirement_keeps_receipts_and_refuses_forgery_purpose_and_replacement() {
    use super::super::{journal::RecordStorage, picker::HeldDestination, preparation::prepare, record::ReceiverRecord};
    use super::super::platform::NativeError;
    use yichen_contracts::{AuthenticatedTransferContext, TransferChecksumAlgorithm, TransferDirection, TransferEnqueueRequest,
        TransferManagementResponse, TransferReceivedStreamClaims, TransferReceiverCommitAcceptance, TransferResourceRequest,
        TransferResumeState, TransferTaskCategory, TransferTaskStatus, UnifiedTransferDescriptor, UnifiedTransferState};
    use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, CoreLimits,
        SourceSnapshot, TransferSession, TransferSink, TransferSource};
    struct FixtureSource { object: TransferObjectRef, bytes: Vec<u8> }
    impl TransferSource for FixtureSource {
        fn describe(&self) -> Result<SourceSnapshot, CoreError> {
            Ok(SourceSnapshot { object: self.object.clone(), total_bytes: self.bytes.len() as u64 })
        }
        fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
            if object != &self.object { return Err(CoreError::Conflict); }
            self.bytes.get(offset as usize..offset as usize + length as usize).map(|bytes| bytes.to_vec()).ok_or(CoreError::LimitExceeded)
        }
    }
    struct FixtureGuard { descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext }
    impl AuthorizationGuard for FixtureGuard {
        fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
            _: AuthorizationPoint) -> Result<(), CoreError> {
            if context == &self.context && descriptor == &self.descriptor { Ok(()) } else { Err(CoreError::Revoked) }
        }
    }
    fn after_queued_release<T, E: std::fmt::Debug>(mut operation: impl FnMut() -> Result<T, E>,
        sharing_conflict: impl Fn(&E) -> bool) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut backoff = Duration::from_millis(1);
        loop {
            match operation() {
                Ok(value) => return value,
                Err(error) if sharing_conflict(&error) && Instant::now() < deadline => {
                    // Drop queues a release; readiness is the original native
                    // operation succeeding, not elapsed time or a new worker.
                    std::thread::park_timeout(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(16));
                }
                Err(error) => panic!("original native release did not permit the next operation: {error:?}"),
            }
        }
    }
    let fixture = owner_fixture(PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit prepared worker")));
    let native = fixture.client.core.native_file_owner.acquire(&fixture.root, fixture.port.config.clone()).unwrap();
    let lifecycle = native.lifecycle().clone();
    let actor = TransferActor::ServerMember { member_id: "historical-member".into(), device_id: "historical-device".into() };
    let bytes = b"original owned appearance".to_vec();
    let sha = yichen_transfer::integrity::sha256(&bytes);
    let publication_version = "a".repeat(64);
    let object_id = yichen_transfer::integrity::sha256(&serde_json::to_vec(&(
        "historical-offline-source", "historical-member", &publication_version, "original-asset")).unwrap());
    let source = FixtureSource { object: TransferObjectRef { domain: "pixel.appearance".into(),
        object_id, version: sha.clone(), binding_generation: 1 }, bytes: bytes.clone() };
    std::fs::create_dir(fixture.root.join("ordinary-output")).unwrap();
    for index in 0..4 {
        let operation = format!("historical-appearance-operation-{index}");
        let cache_id = yichen_transfer::integrity::sha256(operation.as_bytes());
        let receive = ReceiverRequest { source_id: "historical-offline-source", actor: &actor,
            storage_owner: fixture.port.storage_owner(), operation_id: &operation, source: Some(&source.object),
            published_source: None, total_bytes: Some(bytes.len() as u64), expected_sha256: Some(&sha) };
        let mut prepared = if index == 2 {
            prepare(&native, receive, &fixture.root.join("ordinary-output").join("ordinary.bin")).unwrap()
        } else {
            let destination = HeldDestination::private_cache(&native, fixture.port.storage_owner(), &cache_id).unwrap();
            prepare_held(&native, receive, destination).unwrap()
        };
        let original = prepared.preparation().clone();
        prepared.enqueue_intent(TransferEnqueueRequest { operation_id: operation.clone(), chunk_bytes: 32_768,
            resource: TransferResourceRequest::AppearanceDownload { member_id: "historical-member".into(),
                version: publication_version.clone(), asset_id: "original-asset".into(), receiver: original.receiver.clone() } }).unwrap();
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "historical-offline-source".into(), transfer_id: operation.clone(), idempotency_key: operation },
            direction: TransferDirection::Download, source: source.object.clone(), sink: original.receiver.destination.clone(),
            total_bytes: bytes.len() as u64, chunk_bytes: 32_768, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(sha.clone()) };
        let context = AuthenticatedTransferContext { source_id: descriptor.identity.source_id.clone(), actor: actor.clone(),
            session_binding: "synthetic-historical-session".into(), connection_epoch: 1 };
        let guard = Arc::new(FixtureGuard { descriptor: descriptor.clone(), context: context.clone() });
        let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
        let mut session = TransferSession::restore(TransferResumeState { descriptor: descriptor.clone(), actor: actor.clone(),
            staging_id: original.receiver.preparation_id.clone(), state: UnifiedTransferState::Admitted, verified_chunks: vec![],
            verified_sha256: None, expires_at_unix_ms: 100_000 }, descriptor.clone(), context.clone(), 1,
            CoreLimits::default(), guard.as_ref(), &source, &mut sink).unwrap();
        session.receive_chunk(&descriptor.source.version, 0, &bytes, &sha, 1, guard.as_ref(), &mut sink).unwrap();
        sink.verify_received_and_reserve(&mut session, 1, &source).unwrap();
        let acceptance = TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims { protocol_version: 1,
            descriptor: descriptor.clone(), context: context.clone(), ticket_id: "synthetic-ticket".into(),
            receiver: original.receiver.clone(), sha256: sha.clone() }, accepted_revision: 2, accepted_at_unix_ms: 1 };
        sink.record_acceptance(acceptance.clone()).unwrap();
        let receipt = sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &original.receiver.preparation_id,
            sha256: &sha }, &context, guard.as_ref()).unwrap();
        if index != 3 {
            sink.record_host_confirmation(&TransferManagementResponse::Task { task: TransferTaskStatus {
                identity: descriptor.identity.clone(), category: TransferTaskCategory::Appearance, direction: descriptor.direction,
                state: UnifiedTransferState::Completed, total_bytes: bytes.len() as u64, verified_bytes: bytes.len() as u64,
                sent_bytes: bytes.len() as u64, accepted_sequence: 1, revision: 3, display_name: None, owner: None,
                can_cancel: false, error: None }, acceptance: Some(acceptance), receipt: Some(receipt.clone()) }).unwrap();
        }
        // Normal-12's private journal writer has FILE_SHARE_READ only. The
        // new read-only open also shares only reads, so its bilateral Windows
        // share check refuses this still-live writer. This is not a new policy.
        assert!(matches!(native.read_completed_record(&original.record_id), Err(NativeError::Conflict)));
        drop(session); drop(sink);
        let entity_fingerprint = original.selection.staging.fingerprint().unwrap();
        let request = || CompletedCacheRequest { record_id: &original.record_id, receipt: &receipt,
            entity_fingerprint: &entity_fingerprint, source: &source.object, total_bytes: bytes.len() as u64, sha256: &sha };
        assert!(fixture.port.read_range(request(), 0, 1).is_err(), "offline bytes never gain display readability");
        let mut journal = after_queued_release(|| native.read_completed_record(&original.record_id),
            |error| *error == NativeError::Conflict);
        let journal_length = journal.length().unwrap();
        assert!(journal.append_sync(journal_length, b"not-a-journal-effect").is_err(), "completed recovery has no writer");
        assert_eq!(journal.length().unwrap(), journal_length);
        drop(journal);
        if index == 2 {
            assert!(fixture.port.inspect(request()).is_err()); assert!(fixture.port.remove_owned(request()).is_err());
            assert_eq!(std::fs::read(fixture.root.join("ordinary-output").join("ordinary.bin")).unwrap(), bytes);
            continue;
        }
        if index == 3 {
            assert!(fixture.port.inspect(request()).is_err()); assert!(fixture.port.remove_owned(request()).is_err());
            let (_, _, parent) = native.cache_parent(fixture.port.storage_owner(), false).unwrap();
            assert_eq!(std::fs::metadata(parent.join(&original.selection.file_name)).unwrap().len(), bytes.len() as u64,
                "a locally committed but unconfirmed body is not a completed maintenance target");
            assert_eq!(native.read_completed_record(&original.record_id).unwrap().length().unwrap(), journal_length);
            continue;
        }
        let (read_parent, _, _) = native.cache_parent(fixture.port.storage_owner(), false).unwrap();
        let body = after_queued_release(|| read_parent.open_file(std::ffi::OsStr::new(&original.selection.file_name), false),
            |error| *error == NativeError::Conflict);
        assert_eq!(super::super::sink::snapshot_revision(body.snapshot().unwrap()).unwrap(), receipt.object.version,
            "the original confirmed receipt must still bind the final cold body version");
        drop(body);
        fixture.port.inspect(request()).unwrap();
        let forged = TransferCommitReceipt { receipt_id: "forged-receipt".into(), ..receipt.clone() };
        assert!(fixture.port.remove_owned(CompletedCacheRequest { receipt: &forged, ..request() }).is_err());
        let foreign = TransferCommitReceipt { storage_owner: "another-personal-owner".into(), ..receipt.clone() };
        assert!(fixture.port.remove_owned(CompletedCacheRequest { receipt: &foreign, ..request() }).is_err());
        if index == 0 {
            // Only this untouched positive fixture may repeat a refused
            // removal while its known inspection read cap is being released.
            after_queued_release(|| fixture.port.remove_owned(request()), |error| error.code() == "transfer.conflict");
            assert!(fixture.port.inspect(request()).is_err());
        } else {
            let (_, _, parent) = native.cache_parent(fixture.port.storage_owner(), false).unwrap();
            assert!(parent.starts_with(&fixture.root));
            let path = parent.join(&original.selection.file_name);
            after_queued_release(|| std::fs::rename(&path, fixture.root.join("original-retained.body")),
                |error| error.raw_os_error() == Some(32));
            std::fs::write(&path, vec![b'x'; bytes.len()]).unwrap();
            // Remove is first: no replacement read cap can mask a missing
            // entity check with a transient share conflict.
            assert!(fixture.port.remove_owned(request()).is_err()); assert!(fixture.port.inspect(request()).is_err());
            assert_eq!(std::fs::read(path).unwrap(), vec![b'x'; bytes.len()], "same-name replacement is untouched");
        }
        assert_eq!(native.read_completed_record(&original.record_id).unwrap().length().unwrap(), journal_length);
        let recovered = ReceiverRecord::recover(native.read_completed_record(&original.record_id).unwrap(),
            owned_cache_record_owner(&request(), fixture.port.storage_owner()).unwrap()).unwrap();
        assert!(recovered.facts().confirmed); assert_eq!(recovered.facts().receipt.as_ref(), Some(&receipt));
    }
    drop(native);
    fixture.client.shutdown().unwrap();
    let snapshot = lifecycle.snapshot();
    assert!(lifecycle.actual_exit()); assert_eq!(snapshot.host_io_threads, 0); assert_eq!(snapshot.host_supervisor_threads, 0);
}
