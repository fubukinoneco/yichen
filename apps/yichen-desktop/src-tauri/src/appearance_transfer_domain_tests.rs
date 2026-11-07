use super::*;
use crate::pixel_ai_appearance_cache::AppearanceManifest;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use yichen_contracts::{
    ServerPixelRoomAssetKind, ServerPixelRoomAssetPurpose, ServerPixelRoomAssetState,
    TransferChecksumAlgorithm, UNIFIED_TRANSFER_PROTOCOL_VERSION, UnifiedTransferIdentity,
};
use yichen_transfer::core::{CoreLimits, TransferSession};

#[path = "appearance_transfer_lifecycle_tests.rs"]
mod lifecycle_tests;

const SCOPE: &str = "11111111111111111111111111111111";
const MEMBER: &str = "22222222222222222222222222222222";
const DEVICE: &str = "33333333333333333333333333333333";
const OWNER: &str = "4444444444444444444444444444444444444444444444444444444444444444";
const NOW: u64 = 1_900_000_000_000;

fn receiver_fixture(fixture: &Fixture, operation: &str) -> (AppearanceReceiverIntake, UnifiedTransferDescriptor,
    AuthenticatedTransferContext, AppearanceTransferSink) {
    let received = format!("received:{SCOPE}");
    fixture.target.put_manifest(&received, MEMBER, &fixture.version, OWNER, DEVICE, &fixture.manifest).unwrap();
    let intake = fixture.target.prepare_receiver_asset(SCOPE, SCOPE, operation, MEMBER, &fixture.version,
        &fixture.manifest.assets[0].asset_id, DEVICE, OWNER, NOW).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: SCOPE.into(), transfer_id: format!("task-{operation}"), idempotency_key: operation.into() },
        direction: TransferDirection::Download, source: TransferObjectRef { domain: DOMAIN.into(),
            object_id: fixture.manifest.assets[0].asset_id.clone(), version: fixture.manifest.assets[0].sha256.clone(), binding_generation: 1 },
        sink: intake.object.clone(), total_bytes: fixture.bytes.len() as u64, chunk_bytes: 32,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha256(&fixture.bytes)) };
    let context = fixture.context();
    let sink = fixture.target.bind_receiver_intake(&intake, descriptor.clone(), context.clone(), fixture.guard.clone()).unwrap();
    (intake, descriptor, context, sink)
}

fn receive_fixture(fixture: &Fixture, descriptor: &UnifiedTransferDescriptor, sink: &mut AppearanceTransferSink) {
    let mut offset = 0;
    while offset < descriptor.total_bytes {
        let length = descriptor.chunk_length(offset).unwrap();
        let bytes = &fixture.bytes[offset as usize..offset as usize + length as usize];
        sink.write_chunk(descriptor, &sink.preparation.staging_id.clone(), offset, bytes).unwrap();
        sink.record_authenticated_chunk_at(&VerifiedTransferChunk { offset, length, sha256: sha256(bytes) }, NOW + 1).unwrap();
        offset += u64::from(length);
    }
}

fn receiver_acceptance(intake: &AppearanceReceiverIntake, descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext) -> TransferReceiverCommitAcceptance {
    TransferReceiverCommitAcceptance { claims: yichen_contracts::TransferReceivedStreamClaims {
        protocol_version: 1, descriptor: descriptor.clone(), context: context.clone(), ticket_id: "original-ticket".into(),
        receiver: yichen_contracts::TransferReceiverIntent { preparation_id: intake.staging_id.clone(),
            device_id: DEVICE.into(), storage_owner: OWNER.into(), destination: intake.object.clone() },
        sha256: descriptor.expected_sha256.clone().unwrap() }, accepted_revision: 4, accepted_at_unix_ms: NOW }
}

#[test]
fn receiver_intake_lost_enqueue_ack_retains_entity_and_rejects_replacement_or_foreign_owner() {
    let fixture = Fixture::new();
    let (intake, descriptor, context, _) = receiver_fixture(&fixture, "receive-lost-ack");
    let again = fixture.target.prepare_receiver_asset(SCOPE, SCOPE, &intake.operation_id, MEMBER, &fixture.version,
        &intake.asset.asset_id, DEVICE, OWNER, NOW + 1).unwrap();
    assert_eq!(again.staging_id, intake.staging_id);
    assert_eq!(again.descriptor.as_ref(), Some(&descriptor));
    assert_eq!(again.context.as_ref(), Some(&context));
    assert!(matches!(fixture.target.prepare_receiver_asset(SCOPE, SCOPE, &intake.operation_id, MEMBER, &fixture.version,
        &intake.asset.asset_id, DEVICE, "another-owner", NOW + 1), Err(CoreError::Conflict)));
    let connection = fixture.target.open().unwrap();
    connection.execute("DELETE FROM unified_asset_staging WHERE staging_id=?1", [&intake.staging_id]).unwrap();
    assert_eq!(fixture.target.prepare_receiver_asset(SCOPE, SCOPE, &intake.operation_id, MEMBER, &fixture.version,
        &intake.asset.asset_id, DEVICE, OWNER, NOW + 2).unwrap().staging_id, intake.staging_id);
    assert!(fixture.target.bind_receiver_intake(&again, descriptor, context, fixture.guard.clone()).is_err());
    let count: u32 = connection.query_row("SELECT count(*) FROM unified_asset_staging", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 0, "recovery must not fabricate a new physical stage");
}

#[test]
fn receiver_atomic_blob_effect_recovers_original_acceptance_and_receipt_without_stage() {
    let fixture = Fixture::new();
    let (intake, descriptor, context, mut sink) = receiver_fixture(&fixture, "receive-atomic-effect");
    receive_fixture(&fixture, &descriptor, &mut sink);
    let accepted = receiver_acceptance(&intake, &descriptor, &context);
    fixture.target.record_receiver_acceptance(&intake, &accepted).unwrap();
    // Simulate restart after source acceptance but before this SQLite effect.
    let recovered = fixture.target.receiver_intake(SCOPE, SCOPE, &intake.operation_id).unwrap().unwrap();
    assert_eq!(recovered.acceptance.as_ref(), Some(&accepted));
    let receipt = fixture.target.commit_accepted_receiver(&recovered, &accepted, fixture.guard.clone()).unwrap();
    assert!(fixture.target.has_blob(&intake.asset).unwrap());
    let again = fixture.target.commit_accepted_receiver(&recovered, &accepted, fixture.guard.clone()).unwrap();
    assert_eq!(receipt, again);
    let connection = fixture.target.open().unwrap();
    let stages: u32 = connection.query_row("SELECT count(*) FROM unified_asset_staging", [], |row| row.get(0)).unwrap();
    let receipts: u32 = connection.query_row("SELECT count(*) FROM unified_asset_receipts", [], |row| row.get(0)).unwrap();
    assert_eq!((stages, receipts), (0, 1));
    assert!(fixture.target.active(&format!("received:{SCOPE}"), MEMBER).unwrap().is_none(), "blob receipt never activates appearance");
    let mut wrong = accepted.clone();
    wrong.claims.receiver.storage_owner = "different-owner".into();
    assert!(matches!(fixture.target.commit_accepted_receiver(&recovered, &wrong, fixture.guard.clone()), Err(CoreError::ReceiptMismatch)));
}

#[test]
fn receiver_atomic_effect_requires_authenticated_coverage_and_serializes_original_writer() {
    let fixture = Fixture::new();
    let (intake, descriptor, context, mut sink) = receiver_fixture(&fixture, "receive-writer");
    receive_fixture(&fixture, &descriptor, &mut sink);
    let accepted = receiver_acceptance(&intake, &descriptor, &context);
    fixture.target.record_receiver_acceptance(&intake, &accepted).unwrap();
    let mut connection = fixture.target.open().unwrap();
    connection.execute("UPDATE unified_asset_chunks SET authenticated_sha256=NULL WHERE staging_id=?1 AND offset=0", [&intake.staging_id]).unwrap();
    assert!(matches!(fixture.target.commit_accepted_receiver(&intake, &accepted, fixture.guard.clone()), Err(CoreError::Integrity)));
    assert!(!fixture.target.has_blob(&intake.asset).unwrap());
    sink.record_authenticated_chunk_at(&VerifiedTransferChunk { offset: 0, length: 32, sha256: sha256(&fixture.bytes[..32]) }, NOW + 1).unwrap();
    let writer = connection.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
    let cache = fixture.target.clone();
    let old_intake = intake.clone();
    let old_acceptance = accepted.clone();
    let guard = fixture.guard.clone();
    let worker = std::thread::spawn(move || cache.commit_accepted_receiver(&old_intake, &old_acceptance, guard));
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(!worker.is_finished(), "receipt absence cannot bypass a live SQLite writer");
    writer.rollback().unwrap();
    let receipt = worker.join().unwrap().unwrap();
    assert_eq!(receipt.identity, descriptor.identity);
    assert_eq!(fixture.target.lookup_transfer_asset_receipt(&descriptor, &context, OWNER).unwrap(), Some(receipt));
}

#[derive(Default)]
struct Guard(AtomicBool);
impl AuthorizationGuard for Guard {
    fn authorize(
        &self,
        _: &AuthenticatedTransferContext,
        _: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if self.0.load(Ordering::SeqCst) {
            Err(CoreError::Revoked)
        } else {
            Ok(())
        }
    }
}

struct PausedAppearanceGuard {
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
    resume_checks: std::sync::atomic::AtomicUsize,
    deny_resume_check: Option<usize>,
}
impl AuthorizationGuard for PausedAppearanceGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        if *context != self.context || *descriptor != self.descriptor { return Err(CoreError::Conflict); }
        if point != AuthorizationPoint::Resume { return Err(CoreError::InvalidState); }
        let check = self.resume_checks.fetch_add(1, Ordering::SeqCst) + 1;
        if self.deny_resume_check.is_some_and(|denied| check >= denied) { Err(CoreError::Revoked) } else { Ok(()) }
    }
}

#[test]
fn appearance_resume_range_preserves_paused_normal_denial_and_both_current_checks() {
    for deny_resume_check in [None, Some(1), Some(2)] {
        let fixture = Fixture::new();
        fixture.install();
        let (descriptor, context, mut sink, _, staging) = fixture.prepare();
        fixture.write_all(&descriptor, &staging, &mut sink);
        let guard = Arc::new(PausedAppearanceGuard { context, descriptor: descriptor.clone(),
            resume_checks: std::sync::atomic::AtomicUsize::new(0), deny_resume_check });
        sink.guard = guard.clone();
        let length = descriptor.chunk_length(0).unwrap();
        assert_eq!(sink.read_chunk(&descriptor, &staging, 0, length), Err(CoreError::InvalidState));
        assert_eq!(sink.write_chunk(&descriptor, &staging, 0, &fixture.bytes[..length as usize]), Err(CoreError::InvalidState));
        let result = sink.read_resume_chunk(&descriptor, &staging, 0, length);
        if deny_resume_check.is_some() {
            assert_eq!(result, Err(CoreError::Revoked), "both pre-read and post-read qualification can refuse");
        } else {
            assert_eq!(result.unwrap(), fixture.bytes[..length as usize]);
        }
        assert_eq!(guard.resume_checks.load(Ordering::SeqCst), deny_resume_check.unwrap_or(2));
        assert!(!fixture.target.has_blob(&fixture.manifest.assets[0]).unwrap(), "range recovery cannot publish a blob");
        let receipts: u32 = fixture.target.open().unwrap().query_row("SELECT count(*) FROM unified_asset_receipts", [], |row| row.get(0)).unwrap();
        assert_eq!(receipts, 0);
    }
}

struct Fixture {
    source: Arc<AppearanceCache>,
    target: Arc<AppearanceCache>,
    manifest: AppearanceManifest,
    version: String,
    bytes: Vec<u8>,
    guard: Arc<Guard>,
}

#[test]
fn resume_disclosure_qualification_checks_real_rows_and_current_authority_without_io() {
    for deny_resume_check in [None, Some(1), Some(2)] {
        let fixture = Fixture::new();
        fixture.install();
        let (descriptor, context, mut sink, _, staging) = fixture.prepare();
        let guard = Arc::new(PausedAppearanceGuard { context: context.clone(), descriptor: descriptor.clone(),
            resume_checks: std::sync::atomic::AtomicUsize::new(0), deny_resume_check });
        sink.guard = guard.clone();
        assert_eq!(sink.read_chunk(&descriptor, &staging, 0, descriptor.chunk_length(0).unwrap()),
            Err(CoreError::InvalidState));
        let result = sink.qualify_resume(&descriptor, &staging, &context);
        assert_eq!(result, if deny_resume_check.is_some() { Err(CoreError::Revoked) } else { Ok(()) });
        assert_eq!(guard.resume_checks.load(Ordering::SeqCst), deny_resume_check.unwrap_or(2));
        let mut changed = context.clone();
        changed.connection_epoch += 1;
        assert_eq!(sink.qualify_resume(&descriptor, &staging, &changed), Err(CoreError::Conflict));
        let rows: u32 = fixture.target.open().unwrap().query_row("SELECT count(*) FROM unified_asset_chunks", [],
            |row| row.get(0)).unwrap();
        assert_eq!(rows, 0, "qualification must not fake a chunk read or a verified range");
    }
}
impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .canonicalize()
            .expect("workspace");
        let mut random = [0; 16];
        getrandom::fill(&mut random).expect("fixture id");
        let id: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let directory = root
            .join(".validation/appearance-transfer-20261006")
            .join(id);
        let source =
            Arc::new(AppearanceCache::new(&directory.join("source")).expect("source cache"));
        let target =
            Arc::new(AppearanceCache::new(&directory.join("target")).expect("target cache"));
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .expect("header")
                .write_image_data(&[255; 16])
                .expect("PNG");
        }
        let digest = sha256(&bytes);
        let asset = ServerPixelRoomAssetMetadata {
            asset_id: digest[..32].into(),
            owner_member_id: MEMBER.into(),
            purpose: ServerPixelRoomAssetPurpose::Material,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type: "image/png".into(),
            display_name: "appearance.png".into(),
            byte_length: bytes.len() as u64,
            sha256: digest,
            state: ServerPixelRoomAssetState::Ready,
            created_at_unix_ms: NOW,
            updated_at_unix_ms: NOW,
        };
        let manifest = AppearanceManifest {
            character: serde_json::json!({"id":"custom-ai","ownerId":OWNER,"name":"Synthetic","image":{"kind":"asset","assetRef":asset.asset_id,"width":2,"height":2}}),
            assets: vec![asset],
        };
        let version = yichen_server::compute_pixel_ai_appearance_version(
            &manifest.character,
            &manifest.assets,
        )
        .expect("appearance version");
        Self {
            source,
            target,
            manifest,
            version,
            bytes,
            guard: Arc::new(Guard::default()),
        }
    }
    fn install(&self) {
        for cache in [&self.source, &self.target] {
            cache
                .put_manifest(SCOPE, MEMBER, &self.version, OWNER, DEVICE, &self.manifest)
                .expect("manifest control");
        }
        self.source
            .put_blob(&self.manifest.assets[0], &self.bytes)
            .expect("source blob");
    }
    fn context(&self) -> AuthenticatedTransferContext {
        AuthenticatedTransferContext {
            source_id: SCOPE.into(),
            actor: TransferActor::ServerMember {
                member_id: MEMBER.into(),
                device_id: DEVICE.into(),
            },
            session_binding: "synthetic-session".into(),
            connection_epoch: 1,
        }
    }
    fn prepare(
        &self,
    ) -> (
        UnifiedTransferDescriptor,
        AuthenticatedTransferContext,
        AppearanceTransferSink,
        AppearanceBlobSource,
        String,
    ) {
        let preparation = self
            .target
            .prepare_transfer_asset(
                SCOPE,
                MEMBER,
                &self.version,
                &self.manifest.assets[0].asset_id,
                DEVICE,
                OWNER,
                NOW,
            )
            .expect("native preparation");
        let staging = preparation.staging_id.clone();
        let source_object = TransferObjectRef {
            domain: DOMAIN.into(),
            object_id: self.manifest.assets[0].asset_id.clone(),
            version: self.manifest.assets[0].sha256.clone(),
            binding_generation: 1,
        };
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity {
                protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
                source_id: SCOPE.into(),
                transfer_id: staging.clone(),
                idempotency_key: staging.clone(),
            },
            direction: TransferDirection::Download,
            source: source_object.clone(),
            sink: preparation.object.clone(),
            total_bytes: self.bytes.len() as u64,
            chunk_bytes: 32,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(sha256(&self.bytes)),
        };
        let context = self.context();
        let sink = preparation
            .bind(descriptor.clone(), context.clone(), self.guard.clone())
            .expect("bind original source");
        let source = self
            .source
            .transfer_blob_source(&self.manifest.assets[0], source_object)
            .expect("real blob source");
        (descriptor, context, sink, source, staging)
    }
    fn write_all(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        sink: &mut AppearanceTransferSink,
    ) {
        for (index, bytes) in self
            .bytes
            .chunks(descriptor.chunk_bytes as usize)
            .enumerate()
        {
            sink.write_chunk(
                descriptor,
                staging,
                (index * descriptor.chunk_bytes as usize) as u64,
                bytes,
            )
            .expect("chunk");
        }
    }
}

#[test]
fn published_appearance_transfer_source_rechecks_active_version_not_cached_blob_length() {
    use crate::server_pixel_room_appearance::PublishedAppearanceBlobSource;
    use yichen_contracts::IdempotencyContext;

    let fixture = Fixture::new();
    fixture.install();
    let asset = &fixture.manifest.assets[0];
    let object = TransferObjectRef {
        domain: DOMAIN.into(),
        object_id: asset.asset_id.clone(),
        version: asset.sha256.clone(),
        binding_generation: 1,
    };
    assert_eq!(
        PublishedAppearanceBlobSource::new(
            Arc::clone(&fixture.source),
            SCOPE,
            MEMBER,
            &fixture.version,
            asset,
            object.clone(),
        )
        .err(),
        Some(CoreError::SourceUnavailable)
    );
    let publish = |version: &str, previous: Option<&str>, key: char| {
        fixture
            .source
            .apply_mutation(
                SCOPE,
                MEMBER,
                OWNER,
                DEVICE,
                "pixel_room.appearance.publish.commit",
                &serde_json::json!({"content_version":version,"expected_version":previous}),
                &IdempotencyContext::new(
                    key.to_string().repeat(32),
                    "a".repeat(64),
                    "pixel.appearance",
                )
                .unwrap(),
                NOW,
            )
            .unwrap();
    };
    publish(&fixture.version, None, 'b');
    let mut source = PublishedAppearanceBlobSource::new(
        Arc::clone(&fixture.source),
        SCOPE,
        MEMBER,
        &fixture.version,
        asset,
        object.clone(),
    )
    .unwrap();
    assert_eq!(
        source
            .read_chunk(&object, 0, fixture.bytes.len() as u32)
            .unwrap(),
        fixture.bytes
    );
    let mut changed = fixture.manifest.clone();
    changed.character["name"] = serde_json::json!("Changed publication");
    let version =
        yichen_server::compute_pixel_ai_appearance_version(&changed.character, &changed.assets)
            .unwrap();
    fixture
        .source
        .put_manifest(SCOPE, MEMBER, &version, OWNER, DEVICE, &changed)
        .unwrap();
    publish(&version, Some(&fixture.version), 'c');
    assert!(
        fixture.source.has_blob(asset).unwrap(),
        "same immutable PNG remains cached"
    );
    assert_eq!(source.describe().err(), Some(CoreError::Conflict));
    assert_eq!(
        source.read_chunk(&object, 0, 1).err(),
        Some(CoreError::Conflict)
    );
}

#[test]
fn raw_blob_core_commit_is_atomic_and_never_activates_a_manifest() {
    let fixture = Fixture::new();
    fixture.install();
    let (descriptor, context, mut sink, mut source, staging) = fixture.prepare();
    let mut session = TransferSession::enqueue(
        descriptor.clone(),
        context.clone(),
        staging.clone(),
        NOW + 10_000,
        NOW,
        CoreLimits::default(),
        &*fixture.guard,
    )
    .expect("enqueue");
    session.admit(NOW, &*fixture.guard).expect("admit");
    while session
        .transfer_next(NOW, &*fixture.guard, &mut source, &mut sink)
        .expect("raw chunk")
    {}
    assert!(
        !fixture
            .target
            .has_blob(&fixture.manifest.assets[0])
            .expect("not published")
    );
    let digest = session
        .verify(
            &fixture.manifest.assets[0].sha256,
            NOW,
            &*fixture.guard,
            &source,
            &mut sink,
        )
        .expect("source manifest + stored stream");
    assert_eq!(digest, fixture.manifest.assets[0].sha256);
    let receipt = session
        .commit(NOW, &*fixture.guard, &source, &mut sink)
        .expect("domain receipt");
    assert_eq!(receipt.storage_owner, OWNER);
    assert_eq!(receipt.actor, context.actor);
    assert!(
        fixture
            .target
            .has_blob(&fixture.manifest.assets[0])
            .expect("published blob")
    );
    assert_eq!(
        fixture
            .target
            .active(SCOPE, MEMBER)
            .expect("active control"),
        None
    );
    assert_eq!(
        sink.write_chunk(&descriptor, &staging, 0, &fixture.bytes[..32]),
        Err(CoreError::InvalidState)
    );
    assert_eq!(
        sink.read_chunk(&descriptor, &staging, 0, 32),
        Err(CoreError::InvalidState)
    );
    assert_eq!(
        sink.lookup_receipt(&descriptor, &context)
            .expect("receipt without stage"),
        Some(receipt.clone())
    );
    let mut lookup = fixture
        .target
        .transfer_receipt_lookup(descriptor.clone(), &context, OWNER, fixture.guard.clone())
        .expect("receipt-only native factory");
    assert_eq!(
        lookup
            .lookup_receipt(&descriptor, &context)
            .expect("receipt-only lookup"),
        Some(receipt)
    );
    assert_eq!(
        lookup.write_chunk(&descriptor, &staging, 0, &fixture.bytes[..32]),
        Err(CoreError::InvalidState)
    );
}

#[test]
fn authenticated_chunk_evidence_requires_actual_readback_not_stage_length() {
    let fixture = Fixture::new();
    fixture.install();
    let (descriptor, _, mut sink, _, staging) = fixture.prepare();
    fixture.write_all(&descriptor, &staging, &mut sink);
    assert!(
        sink.authenticated_chunks(None, 256)
            .expect("no invented proof")
            .is_empty()
    );
    let proof = VerifiedTransferChunk {
        offset: 0,
        length: 32,
        sha256: sha256(&fixture.bytes[..32]),
    };
    let mut wrong = proof.clone();
    wrong.sha256 = "f".repeat(64);
    assert_eq!(
        sink.record_authenticated_chunk(&wrong),
        Err(CoreError::Integrity)
    );
    sink.record_authenticated_chunk(&proof)
        .expect("H2 expected digest + real readback");
    assert_eq!(
        sink.authenticated_chunks(None, 1).expect("bounded proof"),
        vec![proof]
    );
    assert!(
        sink.authenticated_chunks(Some(0), 1)
            .expect("next page")
            .is_empty()
    );
    assert_eq!(
        sink.authenticated_chunks(None, 257),
        Err(CoreError::LimitExceeded)
    );
    let mut changed = fixture.bytes[..32].to_vec();
    changed[0] ^= 1;
    assert_eq!(
        sink.write_chunk(&descriptor, &staging, 0, &changed),
        Err(CoreError::Conflict)
    );
}

#[test]
fn refreshed_session_invalidates_old_handles_and_checks_inside_the_effect_transaction() {
    let fixture = Fixture::new();
    fixture.install();
    let (descriptor, context, mut old, _, staging) = fixture.prepare();
    old.check(&descriptor, &staging, AuthorizationPoint::WriteStaging)
        .expect("old preflight");
    let mut current = context.clone();
    current.connection_epoch = 2;
    current.session_binding = "renewed-session".into();
    let mut fresh = fixture
        .target
        .resume_transfer_asset(
            &staging,
            descriptor.clone(),
            current.clone(),
            DEVICE,
            OWNER,
            fixture.guard.clone(),
        )
        .expect("same actor renewal");
    let mut connection = fixture.target.open().expect("cache");
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .expect("effect transaction");
    assert_eq!(
        old.check_row(&tx),
        Err(CoreError::Conflict),
        "preflight success is not a transaction fence"
    );
    drop(tx);
    assert_eq!(
        old.write_chunk(&descriptor, &staging, 0, &fixture.bytes[..32]),
        Err(CoreError::Conflict)
    );
    fresh
        .write_chunk(&descriptor, &staging, 0, &fixture.bytes[..32])
        .expect("current handle");
    let mut other = current;
    other.actor = TransferActor::ServerMember {
        member_id: MEMBER.into(),
        device_id: "5".repeat(32),
    };
    assert!(matches!(
        fixture.target.resume_transfer_asset(
            &staging,
            descriptor.clone(),
            other,
            DEVICE,
            OWNER,
            fixture.guard.clone()
        ),
        Err(CoreError::Conflict)
    ));
    assert!(matches!(
        fixture.target.resume_transfer_asset(
            &staging,
            descriptor,
            context,
            DEVICE,
            "another-native-owner",
            fixture.guard.clone()
        ),
        Err(CoreError::Conflict)
    ));
}

#[test]
fn missing_or_corrupt_chunks_and_current_revocation_never_publish() {
    let fixture = Fixture::new();
    fixture.install();
    let (descriptor, context, mut sink, _, staging) = fixture.prepare();
    sink.write_chunk(&descriptor, &staging, 0, &fixture.bytes[..32])
        .expect("partial");
    let commit = |sink: &mut AppearanceTransferSink| {
        sink.commit(
            CommitRequest {
                descriptor: &descriptor,
                staging_id: &staging,
                sha256: &fixture.manifest.assets[0].sha256,
            },
            &context,
            &*fixture.guard,
        )
    };
    assert_eq!(commit(&mut sink), Err(CoreError::Integrity));
    fixture.write_all(&descriptor, &staging, &mut sink);
    fixture.guard.0.store(true, Ordering::SeqCst);
    assert_eq!(commit(&mut sink), Err(CoreError::Revoked));
    fixture.guard.0.store(false, Ordering::SeqCst);
    let mut changed = fixture.bytes[..32].to_vec();
    changed[0] ^= 1;
    fixture
        .target
        .open()
        .expect("cache")
        .execute(
            "UPDATE unified_asset_chunks SET bytes=?3 WHERE staging_id=?1 AND offset=?2",
            params![staging, 0, changed],
        )
        .expect("isolated disk corruption");
    assert_eq!(commit(&mut sink), Err(CoreError::Integrity));
    assert!(
        !fixture
            .target
            .has_blob(&fixture.manifest.assets[0])
            .expect("no publication")
    );
    assert_eq!(
        fixture
            .target
            .lookup_transfer_asset_receipt(&descriptor, &context, OWNER)
            .expect("no receipt"),
        None
    );
}

#[test]
fn publication_removes_staging_and_a_second_worker_cannot_reapply() {
    let fixture = Fixture::new();
    fixture.install();
    let (descriptor, context, mut first, _, staging) = fixture.prepare();
    fixture.write_all(&descriptor, &staging, &mut first);
    let mut second = fixture
        .target
        .resume_transfer_asset(
            &staging,
            descriptor.clone(),
            context.clone(),
            DEVICE,
            OWNER,
            fixture.guard.clone(),
        )
        .expect("second handle");
    let commit = |sink: &mut AppearanceTransferSink| {
        sink.commit(
            CommitRequest {
                descriptor: &descriptor,
                staging_id: &staging,
                sha256: &fixture.manifest.assets[0].sha256,
            },
            &context,
            &*fixture.guard,
        )
    };
    let receipt = commit(&mut first).expect("first publication");
    assert_eq!(commit(&mut second), Err(CoreError::InvalidState));
    assert_eq!(
        second
            .lookup_receipt(&descriptor, &context)
            .expect("query, do not replay"),
        Some(receipt)
    );
    let connection = fixture.target.open().expect("cache");
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM unified_asset_receipts", [], |row| row
                .get::<_, u32>(0))
            .expect("receipt count"),
        1
    );
    assert_eq!(
        connection
            .query_row("SELECT count(*) FROM unified_asset_chunks", [], |row| row
                .get::<_, u32>(
                0
            ))
            .expect("staging gone"),
        0
    );
}

#[test]
fn schema_one_forward_upgrade_preserves_existing_blob_and_active_manifest() {
    let fixture = Fixture::new();
    let connection = Connection::open(&fixture.target.path).expect("actual schema-one fixture");
    connection.execute_batch("BEGIN IMMEDIATE;
        CREATE TABLE manifests(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,person TEXT NOT NULL,device TEXT NOT NULL,document TEXT NOT NULL,PRIMARY KEY(scope,member,version));
        CREATE TABLE active(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,device TEXT NOT NULL,PRIMARY KEY(scope,member));
        CREATE TABLE manifest_parts(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,part INTEGER NOT NULL,total INTEGER NOT NULL,parts INTEGER NOT NULL,fragment TEXT NOT NULL,PRIMARY KEY(scope,member,version,part));
        CREATE TABLE received_manifest_parts(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,offset INTEGER NOT NULL,total INTEGER NOT NULL,fragment TEXT NOT NULL,PRIMARY KEY(scope,member,version,offset));
        CREATE TABLE blobs(digest TEXT PRIMARY KEY,bytes BLOB NOT NULL);
        CREATE TABLE blob_parts(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,asset TEXT NOT NULL,offset INTEGER NOT NULL,bytes BLOB NOT NULL,PRIMARY KEY(scope,member,version,asset,offset));
        CREATE TABLE replays(scope TEXT NOT NULL,member TEXT NOT NULL,key TEXT NOT NULL,fingerprint TEXT NOT NULL,response TEXT NOT NULL,created_ms INTEGER NOT NULL,PRIMARY KEY(scope,member,key));
        CREATE TABLE transfers(scope TEXT NOT NULL,member TEXT NOT NULL,version TEXT NOT NULL,uploaded_bytes INTEGER NOT NULL,PRIMARY KEY(scope,member,version));
        PRAGMA user_version=1; COMMIT;").expect("published schema one");
    connection
        .execute(
            "INSERT INTO manifests VALUES(?1,?2,?3,?4,?5,?6)",
            params![
                SCOPE,
                MEMBER,
                fixture.version,
                OWNER,
                DEVICE,
                fixture.manifest.encoded().expect("manifest")
            ],
        )
        .expect("old manifest");
    connection
        .execute(
            "INSERT INTO active VALUES(?1,?2,?3,?4)",
            params![SCOPE, MEMBER, fixture.version, DEVICE],
        )
        .expect("old active");
    connection
        .execute(
            "INSERT INTO blobs VALUES(?1,?2)",
            params![fixture.manifest.assets[0].sha256, fixture.bytes],
        )
        .expect("old blob");
    drop(connection);
    let upgraded = fixture.target.open().expect("additive upgrade");
    assert_eq!(
        upgraded
            .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .expect("version"),
        4
    );
    assert_eq!(
        fixture
            .target
            .active(SCOPE, MEMBER)
            .expect("original active"),
        Some((fixture.version.clone(), DEVICE.into()))
    );
    assert!(
        fixture
            .target
            .has_blob(&fixture.manifest.assets[0])
            .expect("old bytes remain")
    );
    assert!(
        upgraded
            .execute(
                "INSERT INTO unified_asset_chunks VALUES('missing-stage',0,1,'digest',NULL,x'00')",
                []
            )
            .is_err(),
        "foreign-key check forbids post-publication orphan writes"
    );
}
