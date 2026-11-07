use super::*;
use super::super::lifecycle::*;
use yichen_contracts::UnifiedTransferState;
use yichen_transfer::{CanonicalTransferTask, CanonicalTransferTerminalReason, TaskVisibility};
use yichen_transfer::core::{DISCONNECTION_RETENTION_MS, TransferSessionProgress};

fn upload_intent(fixture: &Fixture, operation: &str) -> AppearanceUploadPreparationSource {
    let asset = &fixture.manifest.assets[0];
    AppearanceUploadPreparationSource { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: SCOPE.into(), transfer_id: format!("task-{operation}"), idempotency_key: operation.into() },
        actor: fixture.context().actor, source: TransferObjectRef { domain: DOMAIN.into(), object_id: asset.asset_id.clone(),
            version: asset.sha256.clone(), binding_generation: 1 }, total_bytes: asset.byte_length,
        chunk_bytes: 32, expected_sha256: asset.sha256.clone(), request_sha256: "a".repeat(64) }
}

fn expired_task(descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext,
    staging_id: &str, request_sha256: &str) -> CanonicalTransferTask {
    CanonicalTransferTask { descriptor: descriptor.clone(), actor: context.actor.clone(), request_sha256: request_sha256.into(), purpose: None,
        receiver_intent: None, receiver_acceptance: None, staging_id: staging_id.into(), expires_at_unix_ms: NOW + 86_400_000,
        progress: TransferSessionProgress { state: UnifiedTransferState::Failed, verified_bytes: 0,
            verified_chunk_count: 0, verified_sha256: None }, visibility: TaskVisibility::Shared, display_name: None,
        accepted_sequence: 1, revision: 8, sent_bytes: 0, receipt: None, created_at_unix_ms: NOW,
        updated_at_unix_ms: NOW + DISCONNECTION_RETENTION_MS, disconnected_at_unix_ms: Some(NOW),
        terminal_reason: Some(CanonicalTransferTerminalReason::DisconnectedExpired), cache_retired_at_unix_ms: None,
        userdata_finalization: None,
        last_activity_at_unix_ms: NOW }
}

#[test]
fn upload_original_operation_retains_one_stage_before_bind_and_after_exact_retirement() {
    let fixture = Fixture::new();
    fixture.install();
    let asset = &fixture.manifest.assets[0];
    fixture.target.put_blob(asset, &fixture.bytes).unwrap();
    let intent = upload_intent(&fixture, "upload-original-intake");
    let prepare = |intent: &AppearanceUploadPreparationSource| fixture.target.prepare_upload_asset(intent,
        MEMBER, &fixture.version, &asset.asset_id, DEVICE, OWNER, NOW);
    let first = prepare(&intent).unwrap();
    let stage = first.staging_id.clone();
    let object = first.object.clone();
    drop(first); // The caller lost the response, not the durable SQLite intent.
    let again = prepare(&intent).unwrap();
    assert_eq!((again.staging_id.as_str(), &again.object), (stage.as_str(), &object));
    let connection = fixture.target.open().unwrap();
    let rows: u64 = connection.query_row("SELECT count(*) FROM unified_asset_staging", [], |row| row.get(0)).unwrap();
    let chunks: u64 = connection.query_row("SELECT count(*) FROM unified_asset_chunks", [], |row| row.get(0)).unwrap();
    assert_eq!((rows, chunks), (1, 0), "preparation contains zero body and has only the original stage");
    let mut other = intent.clone(); other.actor = TransferActor::ServerMember { member_id: MEMBER.into(), device_id: "other-device".into() };
    assert_eq!(prepare(&other).err(), Some(CoreError::Conflict));
    other = intent.clone(); other.request_sha256 = "b".repeat(64);
    assert_eq!(prepare(&other).err(), Some(CoreError::Conflict));
    other = intent.clone(); other.identity.transfer_id = "other-derived-transfer".into();
    assert_eq!(prepare(&other).err(), Some(CoreError::Conflict));
    let descriptor = UnifiedTransferDescriptor { identity: intent.identity.clone(), direction: TransferDirection::Upload,
        source: intent.source.clone(), sink: object.clone(), total_bytes: intent.total_bytes, chunk_bytes: intent.chunk_bytes,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(intent.expected_sha256.clone()) };
    let mut wrong_descriptor = descriptor.clone(); wrong_descriptor.chunk_bytes *= 2;
    assert_eq!(prepare(&intent).unwrap().bind(wrong_descriptor, fixture.context(), fixture.guard.clone()).err(), Some(CoreError::Conflict));
    let context = fixture.context();
    let mut sink = again.bind(descriptor.clone(), context.clone(), fixture.guard.clone()).unwrap();
    sink.write_chunk(&descriptor, &stage, 0, &fixture.bytes[..32]).unwrap();
    let task = expired_task(&descriptor, &context, &stage, &intent.request_sha256);
    let mut not_expired = task.clone(); not_expired.progress.state = UnifiedTransferState::Disconnected;
    assert_eq!(AppearanceExpiredTaskEvidence::from_trusted_expired_task(&not_expired).err(), Some(CoreError::InvalidState));
    let proof = AppearanceExpiredTaskEvidence::from_trusted_expired_task(&task).unwrap();
    assert_eq!(fixture.target.retire_expired_appearance_upload(&proof, DEVICE, "foreign-owner", NOW + DISCONNECTION_RETENTION_MS), Err(CoreError::Conflict));
    let retired = fixture.target.retire_expired_appearance_upload(&proof, DEVICE, OWNER, NOW + DISCONNECTION_RETENTION_MS).unwrap();
    assert_eq!(fixture.target.retire_expired_appearance_upload(&proof, DEVICE, OWNER, NOW + DISCONNECTION_RETENTION_MS + 1).unwrap(), retired);
    assert_eq!(prepare(&intent).err(), Some(CoreError::Expired));
    assert_eq!(sink.write_chunk(&descriptor, &stage, 0, &fixture.bytes[..32]), Err(CoreError::Expired));
    assert_eq!(sink.qualify_resume(&descriptor, &stage, &context), Err(CoreError::Expired));
    assert_eq!(connection.query_row("SELECT count(*) FROM unified_asset_staging WHERE upload_intent_json IS NOT NULL", [], |row| row.get::<_,u64>(0)).unwrap(), 1);
    assert_eq!(connection.query_row("SELECT count(*) FROM unified_asset_chunks", [], |row| row.get::<_,u64>(0)).unwrap(), 0);
    assert_eq!(connection.query_row("SELECT bytes FROM blobs WHERE digest=?1", [&asset.sha256], |row| row.get::<_,Vec<u8>>(0)).unwrap(), fixture.bytes,
        "retiring receive chunks must not delete the existing rendering blob");
    assert_eq!(fixture.target.manifest(SCOPE, MEMBER, &fixture.version).unwrap().assets, fixture.manifest.assets);
}

#[test]
fn appearance_source_checkpoint_preserves_actual_snapshot_and_requires_exact_native_binding() {
    let fixture = Fixture::new();
    fixture.install();
    fixture.install();
    let (descriptor, context, _, source, _) = fixture.prepare();
    let binding = AppearancePublishedSourceBinding { member: MEMBER.into(), version: fixture.version.clone(),
        asset: fixture.manifest.assets[0].clone(), owner_member: MEMBER.into(), native_device: DEVICE.into(), storage_owner: OWNER.into() };
    let digest = "a".repeat(64);
    fixture.source.register_appearance_source_checkpoint(&descriptor, &context, &digest, &binding, &source, fixture.guard.as_ref(), NOW).unwrap();
    let reopened_cache = AppearanceCache::new(fixture.source.path.parent().unwrap()).unwrap();
    let actual = reopened_cache.lookup_appearance_source_checkpoint(&descriptor, &context.actor, &digest, DEVICE, OWNER).unwrap();
    assert_eq!(actual.member, binding.member);
    assert_eq!(actual.asset, binding.asset);
    let reopened = Arc::new(reopened_cache).transfer_blob_source(&actual.asset, descriptor.source.clone()).unwrap();
    assert_eq!(reopened.describe().unwrap(), source.describe().unwrap());
    assert_eq!(fixture.source.lookup_appearance_source_checkpoint(&descriptor, &context.actor, &"b".repeat(64), DEVICE, OWNER).err(), Some(CoreError::Conflict));
    let other_actor = TransferActor::ServerMember { member_id: MEMBER.into(), device_id: "other-device".into() };
    assert_eq!(fixture.source.lookup_appearance_source_checkpoint(&descriptor, &other_actor, &digest, DEVICE, OWNER).err(), Some(CoreError::Conflict));
    assert_eq!(fixture.source.lookup_appearance_source_checkpoint(&descriptor, &context.actor, &digest, DEVICE, "foreign-owner").err(), Some(CoreError::Conflict));
    let mut changed = descriptor.clone(); changed.identity.transfer_id = "new-transfer".into();
    assert_eq!(fixture.source.register_appearance_source_checkpoint(&changed, &context, &digest, &binding, &source, fixture.guard.as_ref(), NOW).err(), Some(CoreError::Conflict));
    fixture.guard.0.store(true, Ordering::SeqCst);
    assert_eq!(fixture.source.register_appearance_source_checkpoint(&descriptor, &context, &digest, &binding, &source, fixture.guard.as_ref(), NOW), Err(CoreError::Revoked));
    assert_eq!(fixture.source.open().unwrap().query_row("SELECT count(*) FROM unified_asset_source_checkpoints", [], |row| row.get::<_,u64>(0)).unwrap(), 1);
}

#[test]
fn local_receiver_continuous_loss_is_not_cleared_by_recovery_query_or_manual_pause() {
    let fixture = Fixture::new();
    let (intake, descriptor, context, mut sink) = receiver_fixture(&fixture, "offline-receiver-retirement");
    let observe = |observation, now| fixture.target.observe_appearance_receiver_connection(&intake, SCOPE, DEVICE, OWNER, observation, now);
    observe(AppearanceReceiverConnection::Disconnected, NOW + 10).unwrap();
    let queried = fixture.target.receiver_intake(SCOPE, SCOPE, &intake.operation_id).unwrap().unwrap();
    assert_eq!(queried.staging_id, intake.staging_id);
    observe(AppearanceReceiverConnection::Recovering, NOW + 100).unwrap();
    let retire = |now| fixture.target.retire_disconnected_appearance_receiver(&intake, SCOPE, DEVICE, OWNER, now);
    assert_eq!(retire(NOW + 10 + DISCONNECTION_RETENTION_MS - 1).err(), Some(CoreError::InvalidState));
    observe(AppearanceReceiverConnection::ManuallyPaused, NOW + 200).unwrap();
    assert_eq!(retire(NOW + 10 + DISCONNECTION_RETENTION_MS).err(), Some(CoreError::InvalidState));
    observe(AppearanceReceiverConnection::ResumedByUser, NOW + 201).unwrap();
    sink.write_chunk(&descriptor, &intake.staging_id, 0, &fixture.bytes[..32]).unwrap();
    sink.record_authenticated_chunk_at(&VerifiedTransferChunk { offset: 0, length: 32, sha256: sha256(&fixture.bytes[..32]) }, NOW + 210).unwrap();
    assert_eq!(retire(NOW + 10 + DISCONNECTION_RETENTION_MS).err(), Some(CoreError::InvalidState), "actual authenticated bytes clear continuous loss");
    observe(AppearanceReceiverConnection::Disconnected, NOW + 220).unwrap();
    observe(AppearanceReceiverConnection::Disconnected, NOW + 500).unwrap();
    observe(AppearanceReceiverConnection::Recovering, NOW + 600).unwrap();
    let retired = retire(NOW + 220 + DISCONNECTION_RETENTION_MS).unwrap();
    assert_eq!(retire(NOW + 220 + DISCONNECTION_RETENTION_MS + 1).unwrap(), retired);
    assert_eq!(sink.read_resume_chunk(&descriptor, &intake.staging_id, 0, 32), Err(CoreError::Expired));
    assert_eq!(fixture.target.bind_receiver_intake(&intake, descriptor, context, fixture.guard.clone()).err(), Some(CoreError::Expired));
    assert_eq!(fixture.target.prepare_receiver_asset(SCOPE, SCOPE, &intake.operation_id, MEMBER, &fixture.version,
        &intake.asset.asset_id, DEVICE, OWNER, NOW + 220 + DISCONNECTION_RETENTION_MS).err(), Some(CoreError::Expired));
    let connection = fixture.target.open().unwrap();
    assert_eq!(connection.query_row("SELECT count(*) FROM unified_asset_chunks", [], |row| row.get::<_,u64>(0)).unwrap(), 0);
    assert_eq!(connection.query_row("SELECT count(*) FROM unified_asset_receiver_intakes", [], |row| row.get::<_,u64>(0)).unwrap(), 1,
        "retired intake remains an original-operation fact, not a new task permission");
}

#[test]
fn local_receiver_commit_unknown_and_retirement_serialize_without_deleting_completed_content() {
    let fixture = Fixture::new();
    let (intake, descriptor, context, mut sink) = receiver_fixture(&fixture, "unknown-receiver-commit");
    receive_fixture(&fixture, &descriptor, &mut sink);
    fixture.target.observe_appearance_receiver_connection(&intake, SCOPE, DEVICE, OWNER, AppearanceReceiverConnection::Disconnected, NOW + 10).unwrap();
    fixture.target.mark_appearance_receiver_commit_requested(&intake, &descriptor, &context, NOW + 11).unwrap();
    assert_eq!(fixture.target.retire_disconnected_appearance_receiver(&intake, SCOPE, DEVICE, OWNER, NOW + 10 + DISCONNECTION_RETENTION_MS), Err(CoreError::EffectUncertain));
    let acceptance = receiver_acceptance(&intake, &descriptor, &context);
    let receipt = fixture.target.commit_accepted_receiver(&intake, &acceptance, fixture.guard.clone()).unwrap();
    assert_eq!(fixture.target.lookup_transfer_asset_receipt(&descriptor, &context, OWNER).unwrap(), Some(receipt));
    assert_eq!(fixture.target.open().unwrap().query_row("SELECT bytes FROM blobs WHERE digest=?1", [&intake.asset.sha256], |row| row.get::<_,Vec<u8>>(0)).unwrap(), fixture.bytes);
    assert!(fixture.target.retire_disconnected_appearance_receiver(&intake, SCOPE, DEVICE, OWNER, NOW + 10 + DISCONNECTION_RETENTION_MS).is_err());
    let (retired_intake, retired_descriptor, retired_context, _) = receiver_fixture(&fixture, "retirement-wins-before-commit");
    fixture.target.observe_appearance_receiver_connection(&retired_intake, SCOPE, DEVICE, OWNER, AppearanceReceiverConnection::Disconnected, NOW + 10).unwrap();
    fixture.target.retire_disconnected_appearance_receiver(&retired_intake, SCOPE, DEVICE, OWNER, NOW + 10 + DISCONNECTION_RETENTION_MS).unwrap();
    assert_eq!(fixture.target.mark_appearance_receiver_commit_requested(&retired_intake, &retired_descriptor, &retired_context, NOW + 10 + DISCONNECTION_RETENTION_MS), Err(CoreError::Expired));
    assert_eq!(fixture.target.record_receiver_acceptance(&retired_intake, &receiver_acceptance(&retired_intake, &retired_descriptor, &retired_context)), Err(CoreError::Expired));
    assert_eq!(fixture.target.open().unwrap().query_row("SELECT count(*) FROM unified_asset_receipts", [], |row| row.get::<_,u64>(0)).unwrap(), 1);
    assert!(fixture.target.has_blob(&intake.asset).unwrap());
}
