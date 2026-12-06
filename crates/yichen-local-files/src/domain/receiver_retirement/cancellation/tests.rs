use super::*;
use yichen_contracts::TransferChecksumAlgorithm;
use yichen_transfer::core::TransferSessionProgress;

fn owner() -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: "native-owner".into(), personal_workspace_id: "personal-source".into(), device_id: "native-device".into() }
}
fn task(direction: TransferDirection) -> CanonicalTransferTask {
    CanonicalTransferTask { descriptor: UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "personal-source".into(), transfer_id: "task".into(), idempotency_key: "original-op".into() },
        direction, source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "a".repeat(64), version: "b".repeat(64), binding_generation: 1 },
        sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "c".repeat(64), version: "d".repeat(64), binding_generation: 1 },
        total_bytes: 8, chunk_bytes: 65_536, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None },
        actor: TransferActor::LocalCaller { caller_id: "native-owner".into(), device_id: "native-device".into() }, request_sha256: "e".repeat(64),
        purpose: None, receiver_intent: None, receiver_acceptance: None, staging_id: "original-stage".into(), expires_at_unix_ms: 1000,
        progress: TransferSessionProgress { state: UnifiedTransferState::Cancelled, verified_bytes: 0, verified_chunk_count: 0, verified_sha256: None },
        visibility: TaskVisibility::Private, display_name: None, accepted_sequence: 1, revision: 2, sent_bytes: 0, receipt: None,
        userdata_finalization: None, created_at_unix_ms: 1, updated_at_unix_ms: 2, disconnected_at_unix_ms: None, terminal_reason: None,
        cache_retired_at_unix_ms: None, last_activity_at_unix_ms: 1 }
}
fn receiver(task: &CanonicalTransferTask) -> ReceiverRetirementBinding {
    let descriptor = &task.descriptor;
    ReceiverRetirementBinding { original_operation_id: descriptor.identity.idempotency_key.clone(), staging_id: task.staging_id.clone(),
        descriptor: Some(descriptor.clone()),
        upload_source: (descriptor.direction == TransferDirection::Upload).then(|| UploadPreparationSource {
            identity: descriptor.identity.clone(), actor: task.actor.clone(), source: descriptor.source.clone(), total_bytes: descriptor.total_bytes,
            chunk_bytes: descriptor.chunk_bytes, expected_sha256: descriptor.expected_sha256.clone(), request_sha256: task.request_sha256.clone() }),
        download_source: (descriptor.direction == TransferDirection::Download).then(|| DownloadPreparationSource {
            source_id: descriptor.identity.source_id.clone(), actor: task.actor.clone(), entry_ref: descriptor.source.object_id.clone(),
            expected_revision: descriptor.source.version.clone(), total_bytes: descriptor.total_bytes }) }
}

#[test]
fn cancelled_evidence_binds_exact_original_stage_source_actor_and_not_disconnect_observation() {
    for direction in [TransferDirection::Upload, TransferDirection::Download] {
        let original = task(direction);
        let evidence = HostCancelledReceiverEvidence::from_trusted_cancelled_task(&original).unwrap();
        let mut expected = receiver(&original);
        assert!(matches!(evidence.retirement_update(&expected, &owner(), true), Ok(ConnectionUpdate::Cancelled)));
        assert!(matches!(evidence.retirement_update(&expected, &owner(), false), Err(FileError::Conflict)));
        expected.original_operation_id = "other-op".into();
        assert!(matches!(evidence.retirement_update(&expected, &owner(), true), Err(FileError::Conflict)));
        expected = receiver(&original); expected.staging_id = "other-stage".into();
        assert!(matches!(evidence.retirement_update(&expected, &owner(), true), Err(FileError::Conflict)));
        expected = receiver(&original); expected.descriptor.as_mut().unwrap().sink.version = "foreign-version".into();
        assert!(matches!(evidence.retirement_update(&expected, &owner(), true), Err(FileError::Conflict)));
        let foreign = TrustedFileActor::LocalOwner { owner_id: "native-owner".into(), personal_workspace_id: "personal-source".into(), device_id: "foreign-device".into() };
        assert!(matches!(evidence.retirement_update(&receiver(&original), &foreign, true), Err(FileError::Conflict)));
        let mut expected = receiver(&original);
        if let Some(source) = &mut expected.upload_source { source.request_sha256 = "f".repeat(64); }
        if let Some(source) = &mut expected.download_source { source.total_bytes += 1; }
        assert!(matches!(evidence.retirement_update(&expected, &owner(), true), Err(FileError::Conflict)));
    }
}

#[test]
fn cancelled_evidence_rejects_unaccepted_shared_commit_unknown_and_receipted_rows() {
    let original = task(TransferDirection::Upload);
    for state in [UnifiedTransferState::Queued, UnifiedTransferState::Failed, UnifiedTransferState::Committing,
        UnifiedTransferState::EffectUncertain, UnifiedTransferState::Completed] {
        let mut changed = original.clone(); changed.progress.state = state;
        assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
    }
    let mut changed = original.clone(); changed.revision = 0;
    assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
    changed = original.clone(); changed.accepted_sequence = 0;
    assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
    changed = original.clone(); changed.visibility = TaskVisibility::Shared;
    assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
    changed = original.clone(); changed.descriptor.direction = TransferDirection::LocalCopy;
    assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
    changed = original.clone(); changed.actor = TransferActor::ServerMember { member_id: "native-owner".into(), device_id: "native-device".into() };
    assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
    changed = original.clone(); changed.receipt = Some(TransferCommitReceipt { identity: original.descriptor.identity.clone(), status: TransferCommitStatus::Committed,
        object: original.descriptor.sink.clone(), storage_owner: "native-owner".into(), actor: original.actor,
        size_bytes: 8, sha256: "f".repeat(64), receipt_id: "prior-effect".into() });
    assert!(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&changed).is_err());
}
