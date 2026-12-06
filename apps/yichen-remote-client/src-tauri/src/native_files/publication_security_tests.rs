use super::*;
use yichen_contracts::{TransferChecksumAlgorithm, TransferCommitStatus, TransferReceivedStreamClaims};

fn entity(id: u8) -> Entity {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { Entity { volume: 1, id: [id; 16], birth: 1 } }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    { Entity::fixture(1, u64::from(id)) }
}

fn pending(private: bool) -> (Recovery, Preparation, TransferCommitReceipt) {
    let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() };
    let object = |id: &str| TransferObjectRef { domain: "system.local_file_manager".into(), object_id: id.into(),
        version: "fixture-version".into(), binding_generation: 1 };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let parent_path_native = "C:\\owned-fixture".encode_utf16().collect();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let parent_path_native = b"/owned-fixture".to_vec();
    let mut prepared = Preparation { record_id: "a".repeat(64), operation_id: "original-operation".into(),
        source_id: "fixture-source".into(), actor: actor.clone(), receiver: TransferReceiverIntent {
            preparation_id: "original-preparation".into(), device_id: "fixture-device".into(),
            storage_owner: "fixture-native-owner".into(), destination: object("destination") },
        source: Some(object("source")), published_source: None, total_bytes: Some(0), expected_sha256: Some("b".repeat(64)),
        purpose: DestinationPurpose::UserSelected, selection: Selection { parent_path_native, parent: entity(1),
            file_name: "download.bin".into(), private_directory_name: "private-stage".into(), private_directory: entity(2),
            staging_name: "stage.bin".into(), staging: entity(3) } };
    if private {
        let cache_id = "c".repeat(64);
        prepared.purpose = DestinationPurpose::PrivateAppearanceCache { cache_object_id: cache_id.clone() };
        prepared.selection.file_name = format!("{cache_id}.body");
        prepared.source.as_mut().unwrap().domain = "pixel.appearance".into();
        prepared.source.as_mut().unwrap().version = "b".repeat(64);
    }
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: prepared.source_id.clone(), transfer_id: "original-task".into(), idempotency_key: prepared.operation_id.clone() },
        direction: TransferDirection::Download, source: prepared.source.clone().unwrap(),
        sink: prepared.receiver.destination.clone(), total_bytes: 0, chunk_bytes: 4,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: prepared.expected_sha256.clone() };
    let context = AuthenticatedTransferContext { source_id: prepared.source_id.clone(), actor: actor.clone(),
        session_binding: "fixture-session".into(), connection_epoch: 1 };
    let mut recovery = Recovery::default();
    recovery.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    recovery.apply(Event::Bound { descriptor: descriptor.clone(), context: context.clone(), userdata_prepared_fingerprint: None }).unwrap();
    recovery.apply(Event::CommitIntent { sha256: "b".repeat(64) }).unwrap();
    recovery.apply(Event::Accepted { acceptance: TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims {
        protocol_version: 1, descriptor: descriptor.clone(), context, ticket_id: "fixture-ticket".into(),
        receiver: prepared.receiver.clone(), sha256: "b".repeat(64) }, accepted_revision: 2, accepted_at_unix_ms: 1 } }).unwrap();
    let receipt = TransferCommitReceipt { identity: descriptor.identity, status: TransferCommitStatus::Committed,
        object: descriptor.sink, storage_owner: prepared.receiver.storage_owner.clone(), actor, size_bytes: 0,
        sha256: "b".repeat(64), receipt_id: prepared.operation_id.clone() };
    (recovery, prepared, receipt)
}

fn applied(prepared: &Preparation) -> Event {
    Event::PublicationSecurityApplied { entity: prepared.selection.staging.clone(), parent: prepared.selection.parent.clone(),
        dacl_sha256: [1; 32], parent_dacl_sha256: [2; 32] }
}

#[test]
fn original_publication_requires_security_proof_and_exact_stage_parent_before_receipt() {
    let (mut recovery, prepared, receipt) = pending(false);
    let complete = Event::Receipt { receipt, entity: prepared.selection.staging.clone() };
    assert_eq!(recovery.validate(&applied(&prepared)), Err(RecordError::Invalid));
    recovery.apply(Event::PublicationSecurityRequired).unwrap();
    assert_eq!(recovery.validate(&applied(&prepared)), Err(RecordError::Invalid));
    recovery.apply(Event::Dispatch).unwrap();
    assert!(recovery.publication_security_required && !recovery.publication_security_applied);
    assert_eq!(recovery.validate(&complete), Err(RecordError::Invalid), "bytes/identity alone cannot complete new dispatch");
    assert_eq!(recovery.validate(&Event::Dispatch), Err(RecordError::Invalid), "original dispatch is never replayable");
    for field in 0..4 {
        let mut wrong = applied(&prepared);
        let Event::PublicationSecurityApplied { entity: stage, parent, dacl_sha256, parent_dacl_sha256 } = &mut wrong else { unreachable!() };
        match field { 0 => *stage = entity(4), 1 => *parent = entity(4),
            2 => *dacl_sha256 = [0; 32], _ => *parent_dacl_sha256 = [0; 32] }
        assert_eq!(recovery.validate(&wrong), Err(RecordError::Invalid));
    }
    let encoded = serde_json::to_vec(&applied(&prepared)).unwrap();
    recovery.apply(serde_json::from_slice(&encoded).unwrap()).unwrap();
    assert!(recovery.publication_security_applied);
    recovery.apply(complete).unwrap();
    assert!(recovery.receipt.is_some());
}

#[test]
fn original_legacy_receipts_remain_valid_and_private_destinations_do_not_normalize() {
    let (mut legacy, prepared, receipt) = pending(false);
    legacy.apply(serde_json::from_str(r#"{"event":"dispatch"}"#).unwrap()).unwrap();
    assert!(!legacy.publication_security_required);
    legacy.apply(Event::Receipt { receipt, entity: prepared.selection.staging.clone() }).unwrap();
    let (mut private, prepared, receipt) = pending(true);
    assert_eq!(private.validate(&Event::PublicationSecurityRequired), Err(RecordError::Invalid));
    private.apply(Event::Dispatch).unwrap();
    assert_eq!(private.validate(&applied(&prepared)), Err(RecordError::Invalid));
    private.apply(Event::Receipt { receipt, entity: prepared.selection.staging.clone() }).unwrap();
    assert!(!private.publication_security_required && !private.publication_security_applied);
}
