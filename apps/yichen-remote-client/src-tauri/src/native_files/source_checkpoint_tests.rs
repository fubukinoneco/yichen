use super::*;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use yichen_contracts::{TransferChecksumAlgorithm, TransferCommitStatus, TransferObjectRef};

#[derive(Clone, Default)]
struct Memory {
    bytes: Arc<Mutex<Vec<u8>>>,
    fail_after_write: Arc<AtomicBool>,
}
impl RecordStorage for Memory {
    fn length(&self) -> Result<u64, RecordError> { Ok(self.bytes.lock().unwrap().len() as u64) }
    fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        self.bytes.lock().unwrap().get(offset as usize..offset as usize + length as usize)
            .map(<[u8]>::to_vec).ok_or(RecordError::Unavailable)
    }
    fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        let mut stored = self.bytes.lock().unwrap();
        assert_eq!(stored.len() as u64, offset);
        stored.extend_from_slice(bytes);
        if self.fail_after_write.load(Ordering::Acquire) { Err(RecordError::Unavailable) } else { Ok(()) }
    }
}

fn preparation() -> UploadPreparation {
    let owner = UploadOwner { server_id: "server".into(), source_id: "workspace".into(),
        actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() }, storage_owner: "person".into() };
    let workspace_request = WorkspaceTransferUploadRequest { workspace_id: owner.source_id.clone(), operation_id: "original-op".into(),
        picker_item_ref: "d".repeat(64), parent_ref: "c".repeat(64), name: "original.bin".into() };
    let object = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "a".repeat(64),
        version: "b".repeat(64), binding_generation: 1 };
    #[cfg(windows)]
    let (locator, parent, entity) = (
        "I:\\owned-only\\source.bin".encode_utf16().collect(),
        super::super::super::recovery::Entity { volume: 1, id: [1; 16], birth: 1 },
        super::super::super::recovery::Entity { volume: 1, id: [2; 16], birth: 2 });
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let (locator, parent, entity) = (b"/owned-only/source.bin".to_vec(),
        super::super::super::recovery::Entity::fixture(1, 1), super::super::super::recovery::Entity::fixture(1, 2));
    let source = SourceProof { locator, parent, entity, object: object.clone(), total_bytes: 5 };
    let request = TransferEnqueueRequest { operation_id: workspace_request.operation_id.clone(), chunk_bytes: 4,
        resource: TransferResourceRequest::FileUpload { parent_ref: workspace_request.parent_ref.clone(), name: workspace_request.name.clone(),
            overwrite: None, source: object, total_bytes: 5 } };
    UploadPreparation::new(owner, workspace_request, request, source).unwrap()
}

fn descriptor(prepared: &UploadPreparation) -> UnifiedTransferDescriptor {
    UnifiedTransferDescriptor { identity: prepared.identity.clone(), direction: TransferDirection::Upload,
        source: prepared.source.object.clone(), sink: TransferObjectRef { domain: "system.local_file_manager".into(),
            object_id: "original-host-stage".into(), version: "original-stage-entity".into(), binding_generation: 1 },
        total_bytes: 5, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None }
}
fn bound(memory: Memory, prepared: &UploadPreparation) -> UploadRecord<Memory> {
    let mut record = UploadRecord::create(memory, prepared.clone()).unwrap();
    record.append(UploadEvent::EnqueueDispatched).unwrap();
    record.append(UploadEvent::Bound { descriptor: descriptor(prepared), actor: prepared.owner.actor.clone() }).unwrap();
    record.append(UploadEvent::Accepted { sequence: 37 }).unwrap();
    record
}

#[test]
fn cold_upload_dispatched_without_ack_queries_only_original_protocol_identity() {
    let prepared = preparation();
    let memory = Memory::default();
    let mut record = UploadRecord::create(memory.clone(), prepared.clone()).unwrap();
    assert!(matches!(record.facts().original_action().unwrap(), TransferManagementRequest::Enqueue { request } if request == prepared.request));
    record.append(UploadEvent::EnqueueDispatched).unwrap();
    let recovered = UploadRecord::recover(record.into_storage(), &prepared.owner, &prepared.workspace_request).unwrap();
    assert!(recovered.facts().descriptor.is_none());
    assert!(matches!(recovered.facts().original_action().unwrap(), TransferManagementRequest::Query { identity } if identity == prepared.identity));
    let encoded = serde_json::to_string(recovered.facts().preparation.as_ref().unwrap()).unwrap();
    assert!(!encoded.contains("password") && !encoded.contains("bearer") && !encoded.contains("session_binding"));
}

#[test]
fn cold_upload_record_preserves_exact_ranges_sequence_digest_and_unknown_finish() {
    let prepared = preparation();
    let mut record = bound(Memory::default(), &prepared);
    let first = VerifiedTransferChunk { offset: 0, length: 4, sha256: "e".repeat(64) };
    record.append(UploadEvent::Verified { chunk: first.clone() }).unwrap();
    assert_eq!(record.append(UploadEvent::ContentDigest { sha256: "f".repeat(64) }), Err(RecordError::Invalid));
    record.append(UploadEvent::Verified { chunk: VerifiedTransferChunk { offset: 4, length: 1, sha256: "f".repeat(64) } }).unwrap();
    let digest = "9".repeat(64);
    record.append(UploadEvent::ContentDigest { sha256: digest.clone() }).unwrap();
    record.append(UploadEvent::FinishDispatched).unwrap();
    let mut recovered = UploadRecord::recover(record.into_storage(), &prepared.owner, &prepared.workspace_request).unwrap();
    assert_eq!(recovered.facts().accepted_sequence, Some(37));
    assert_eq!(recovered.facts().verified.get(&0), Some(&first));
    assert_eq!(recovered.facts().descriptor.as_ref(), Some(&descriptor(&prepared)));
    assert_eq!(recovered.facts().finish_sha256, Some(digest.clone()));
    assert!(recovered.facts().finish_dispatched);
    assert!(matches!(recovered.facts().original_action().unwrap(), TransferManagementRequest::Query { identity } if identity == prepared.identity));
    assert_eq!(recovered.append(UploadEvent::FinishDispatched), Err(RecordError::Invalid));
    let receipt = TransferCommitReceipt { receipt_id: "original-receipt".into(), identity: prepared.identity.clone(),
        actor: prepared.owner.actor.clone(), object: descriptor(&prepared).sink, status: TransferCommitStatus::Committed,
        storage_owner: "original-host-owner".into(), size_bytes: 5, sha256: digest };
    recovered.append(UploadEvent::Receipt { receipt: receipt.clone() }).unwrap();
    let completed = UploadRecord::recover(recovered.into_storage(), &prepared.owner, &prepared.workspace_request).unwrap();
    assert_eq!(completed.facts().receipt.as_ref(), Some(&receipt));
}

#[test]
fn cold_upload_never_rebinds_server_source_member_device_or_original_selection() {
    let prepared = preparation();
    let memory = bound(Memory::default(), &prepared).into_storage();
    for changed in 0..5 {
        let mut owner = prepared.owner.clone();
        match changed {
            0 => owner.server_id = "another-server".into(), 1 => owner.source_id = "another-source".into(),
            2 => owner.actor = TransferActor::ServerMember { member_id: "another-member".into(), device_id: "device".into() },
            3 => owner.actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "another-device".into() },
            _ => owner.storage_owner = "another-person".into(),
        }
        assert!(matches!(UploadRecord::recover(memory.clone(), &owner, &prepared.workspace_request), Err(RecordError::Quarantined)));
    }
    for changed in 0..4 {
        let mut request = prepared.workspace_request.clone();
        match changed { 0 => request.parent_ref = "7".repeat(64), 1 => request.name = "another.bin".into(),
            2 => request.picker_item_ref = "8".repeat(64), _ => request.operation_id = "another-op".into() }
        assert!(matches!(UploadRecord::recover(memory.clone(), &prepared.owner, &request), Err(RecordError::Quarantined)));
    }
    let mut changed = prepared.clone(); changed.source.object.version = "0".repeat(64);
    assert_eq!(changed.validate(), Err(RecordError::Invalid));
}

#[test]
fn cold_upload_unknown_record_write_and_torn_tail_never_allow_another_enqueue() {
    let prepared = preparation(); let memory = Memory::default();
    let mut record = UploadRecord::create(memory.clone(), prepared.clone()).unwrap();
    memory.fail_after_write.store(true, Ordering::Release);
    assert_eq!(record.append(UploadEvent::EnqueueDispatched), Err(RecordError::Unavailable));
    assert_eq!(record.append(UploadEvent::EnqueueDispatched), Err(RecordError::Quarantined));
    memory.fail_after_write.store(false, Ordering::Release);
    let recovered = UploadRecord::recover(memory.clone(), &prepared.owner, &prepared.workspace_request).unwrap();
    assert!(matches!(recovered.facts().original_action().unwrap(), TransferManagementRequest::Query { .. }));
    let original_length = memory.length().unwrap();
    memory.bytes.lock().unwrap().pop();
    assert!(matches!(UploadRecord::recover(memory.clone(), &prepared.owner, &prepared.workspace_request), Err(RecordError::Quarantined)));
    assert_eq!(memory.length().unwrap(), original_length - 1, "recovery never truncates or adopts a torn intent");
}

#[test]
fn automatic_upload_discovery_is_only_dispatched_original_person_device_and_not_a_new_enqueue() {
    use super::super::super::upload_resume::resumable_preparation;
    let prepared = preparation();
    let mut record = UploadRecord::create(Memory::default(), prepared.clone()).unwrap();
    assert!(resumable_preparation(record.facts(), "person", "device").is_none());
    record.append(UploadEvent::EnqueueDispatched).unwrap();
    assert_eq!(resumable_preparation(record.facts(), "person", "device"), Some(&prepared));
    assert!(resumable_preparation(record.facts(), "another-person", "device").is_none());
    assert!(resumable_preparation(record.facts(), "person", "another-device").is_none());
    assert!(matches!(record.facts().original_action().unwrap(), TransferManagementRequest::Query { identity } if identity == prepared.identity));
}
