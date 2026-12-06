use yichen_contracts::{
    TransferActor, TransferChecksumAlgorithm, TransferCommitReceipt, TransferCommitStatus,
    TransferDirection, TransferObjectRef, TransferReceiverIntent, UnifiedTransferDescriptor,
    UnifiedTransferIdentity,
};
use yichen_transfer::core::SourceSnapshot;

use super::consumer::CallBinding;
use super::{
    CapturedUserDataCall, CapturedUserDataDownload, USER_DATA_BRIDGE_BYTES, USER_DATA_BULK_DOMAIN,
    USER_DATA_LIST_MAX_BYTES, USER_DATA_MAX_BYTES, UserDataBulkKind, VerifiedUserDataResult,
};

fn binding(kind: UserDataBulkKind) -> CallBinding {
    CallBinding {
        port_id: "native-port".into(),
        source_id: "source-workspace".into(),
        source_revision: "revision-one".into(),
        identity_epoch: "epoch-one".into(),
        remote_session_id: "remote-session".into(),
        client_session_nonce: "captured-nonce".into(),
        actor: TransferActor::ServerMember {
            member_id: "member-one".into(),
            device_id: "device-one".into(),
        },
        component_id: "yichen.reader".into(),
        originating_instance_id: "captured-instance".into(),
        request_id: "original-local-call".into(),
        operation_id: "a".repeat(32),
        relative_path: "notes.json".into(),
        kind,
    }
}

fn prepared(kind: UserDataBulkKind, size: usize) -> CapturedUserDataDownload {
    CapturedUserDataDownload::new(
        CapturedUserDataCall::synthetic(binding(kind)),
        SourceSnapshot {
            object: TransferObjectRef {
                domain: USER_DATA_BULK_DOMAIN.into(),
                object_id: "captured-owner-object".into(),
                version: "b".repeat(64),
                binding_generation: 7,
            },
            total_bytes: size as u64,
        },
        "b".repeat(64),
        "c".repeat(64),
    )
    .unwrap()
}

fn original(
    p: &CapturedUserDataDownload,
) -> (
    UnifiedTransferDescriptor,
    TransferReceiverIntent,
    TransferCommitReceipt,
) {
    let receiver = TransferReceiverIntent {
        preparation_id: "native-preparation".into(),
        device_id: "device-one".into(),
        storage_owner: "local-person".into(),
        destination: TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: "held-result".into(),
            version: "prepared-entity".into(),
            binding_generation: 3,
        },
    };
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: "source-workspace".into(),
            transfer_id: "original-task".into(),
            idempotency_key: "a".repeat(32),
        },
        direction: TransferDirection::Download,
        source: p.source().object.clone(),
        sink: receiver.destination.clone(),
        total_bytes: p.source().total_bytes,
        chunk_bytes: 1_048_576,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(p.sha256().into()),
    };
    let mut committed = receiver.destination.clone();
    committed.version = "committed-entity-revision".into();
    let receipt = TransferCommitReceipt {
        identity: descriptor.identity.clone(),
        status: TransferCommitStatus::Committed,
        object: committed,
        storage_owner: receiver.storage_owner.clone(),
        actor: p.call().binding.actor.clone(),
        size_bytes: p.source().total_bytes,
        sha256: p.sha256().into(),
        receipt_id: "original-receipt".into(),
    };
    (descriptor, receiver, receipt)
}

fn completed(kind: UserDataBulkKind, size: usize) -> VerifiedUserDataResult {
    let p = prepared(kind, size);
    let (descriptor, receiver, receipt) = original(&p);
    VerifiedUserDataResult::from_original_completion(
        p,
        descriptor,
        receiver,
        receipt,
        "original-record".into(),
        "d".repeat(64),
    )
    .unwrap()
}

#[test]
fn empty_ready_and_full_legal_results_keep_original_receipt_and_bounded_local_reads() {
    for (kind, size) in [
        (UserDataBulkKind::Read, 0),
        (UserDataBulkKind::Read, USER_DATA_MAX_BYTES),
        (UserDataBulkKind::List, USER_DATA_LIST_MAX_BYTES),
    ] {
        let result = completed(kind, size);
        assert_eq!(result.receipt().size_bytes, size as u64);
        assert_eq!(result.record_id(), "original-record");
        assert_eq!(result.entity_fingerprint(), "d".repeat(64));
        assert_eq!(result.receiver().device_id, "device-one");
        assert_eq!(result.descriptor().identity.idempotency_key, "a".repeat(32));
        assert_eq!(
            result.prepared().host_prepared_fingerprint(),
            "c".repeat(64)
        );
        let ref_id = result.reference().result_ref.clone();
        let mut offset = 0;
        loop {
            let length = result
                .plan_read(&ref_id, offset, USER_DATA_BRIDGE_BYTES as u32)
                .unwrap();
            let chunk = result
                .completed_chunk(
                    &ref_id,
                    offset,
                    USER_DATA_BRIDGE_BYTES as u32,
                    vec![255; length as usize],
                )
                .unwrap();
            assert_eq!(chunk.next_offset, offset + length);
            assert_eq!(chunk.size_bytes, size as u32);
            assert_eq!(
                chunk.prepared_fingerprint,
                result.reference().prepared_fingerprint
            );
            assert!(serde_json::to_vec(&chunk).unwrap().len() < 180_224);
            offset = chunk.next_offset;
            if offset == size as u32 {
                break;
            }
        }
        assert_eq!(offset, size as u32);
        assert!(result.plan_read("other-result", 0, 1).is_err());
        assert!(
            result
                .plan_read(&ref_id, 0, USER_DATA_BRIDGE_BYTES as u32 + 1)
                .is_err()
        );
        assert!(result.plan_read(&ref_id, size as u32 + 1, 1).is_err());
        assert!(result.completed_chunk(&ref_id, 0, 1, vec![1, 2]).is_err());
    }
}

#[test]
fn completion_never_accepts_other_actor_operation_source_receiver_or_receipt() {
    for case in 0..13 {
        let p = prepared(UserDataBulkKind::Read, 1);
        let (mut descriptor, mut receiver, mut receipt) = original(&p);
        match case {
            0 => descriptor.direction = TransferDirection::Upload,
            1 => descriptor.identity.idempotency_key = "e".repeat(32),
            2 => descriptor.identity.source_id = "other-source".into(),
            3 => descriptor.source.binding_generation += 1,
            4 => descriptor.total_bytes = 2,
            5 => descriptor.expected_sha256 = Some("e".repeat(64)),
            6 => receiver.destination.object_id = "other-receiver".into(),
            7 => receipt.identity.transfer_id = "other-task".into(),
            8 => {
                receipt.actor = TransferActor::ServerMember {
                    member_id: "other-member".into(),
                    device_id: "device-one".into(),
                }
            }
            9 => receipt.storage_owner = "other-person".into(),
            10 => receipt.object.binding_generation += 1,
            11 => receipt.sha256 = "e".repeat(64),
            12 => receiver.device_id = "other-device".into(),
            _ => unreachable!(),
        }
        assert!(
            VerifiedUserDataResult::from_original_completion(
                p,
                descriptor,
                receiver,
                receipt,
                "original-record".into(),
                "d".repeat(64)
            )
            .is_err(),
            "case {case}"
        );
    }
}

#[test]
fn result_fingerprint_freezes_original_call_owner_observation_and_actual_size_hash() {
    let baseline = prepared(UserDataBulkKind::Read, 1);
    for case in 0..10 {
        let mut captured = binding(UserDataBulkKind::Read);
        let mut source = baseline.source().clone();
        let mut sha256 = baseline.sha256().to_owned();
        let mut host_fp = baseline.host_prepared_fingerprint().to_owned();
        match case {
            0 => captured.operation_id = "e".repeat(32),
            1 => captured.relative_path = "other.json".into(),
            2 => captured.component_id = "yichen.video_player".into(),
            3 => captured.originating_instance_id = "reopened-instance".into(),
            4 => {
                captured.actor = TransferActor::ServerMember {
                    member_id: "member-one".into(),
                    device_id: "other-device".into(),
                }
            }
            5 => source.object.object_id = "later-owner-capture".into(),
            6 => source.object.binding_generation += 1,
            7 => source.total_bytes = 0,
            8 => { sha256 = "e".repeat(64); source.object.version = sha256.clone(); },
            9 => host_fp = "e".repeat(64),
            _ => unreachable!(),
        }
        let changed = CapturedUserDataDownload::new(
            CapturedUserDataCall::synthetic(captured),
            source,
            sha256,
            host_fp,
        )
        .unwrap();
        assert_ne!(
            changed.reference().result_ref,
            baseline.reference().result_ref,
            "case {case}"
        );
        if case >= 5 {
            assert_eq!(changed.result_id(), baseline.result_id());
        }
    }
}

#[test]
fn capture_rejects_wrong_domain_mutation_kind_and_sizes_not_business_valid() {
    for (kind, size) in [
        (UserDataBulkKind::Read, USER_DATA_MAX_BYTES + 1),
        (UserDataBulkKind::List, USER_DATA_LIST_MAX_BYTES + 1),
        (UserDataBulkKind::AtomicReplace, 0),
    ] {
        assert!(
            CapturedUserDataDownload::new(
                CapturedUserDataCall::synthetic(binding(kind)),
                SourceSnapshot {
                    object: prepared(UserDataBulkKind::Read, 0).source().object.clone(),
                    total_bytes: size as u64
                },
                "b".repeat(64),
                "c".repeat(64)
            )
            .is_err()
        );
    }
    let mut source = prepared(UserDataBulkKind::Read, 0).source().clone();
    source.object.domain = "component.file_asset".into();
    assert!(
        CapturedUserDataDownload::new(
            CapturedUserDataCall::synthetic(binding(UserDataBulkKind::Read)),
            source,
            "b".repeat(64),
            "c".repeat(64)
        )
        .is_err()
    );
}
