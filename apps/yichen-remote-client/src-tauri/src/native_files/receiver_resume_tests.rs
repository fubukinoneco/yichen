use super::*;
use super::super::{receiver_capacity::remaining_verified_bytes, receiver_retirement::receiver_fixture,
    recovery::Event};
use yichen_contracts::{AuthenticatedTransferContext, TransferChecksumAlgorithm, TransferDirection,
    TransferEnqueueRequest, TransferObjectRef, TransferResourceRequest, VerifiedTransferChunk};

const FILE_BYTES: u64 = 65_540;

fn state(facts: &Recovery) -> State {
    State { record_id: facts.preparation.as_ref().unwrap().record_id.clone(), paused: false,
        disconnected_since: None, auto_resume_failed_session_sha256: None }
}

fn enqueued() -> Recovery {
    let mut prepared = receiver_fixture();
    let entry_ref = "b".repeat(64);
    let expected_revision = "published-revision".to_owned();
    // The retirement fixture's generic source is not a published File Manager selector.
    prepared.source = None;
    prepared.total_bytes = Some(FILE_BYTES);
    prepared.published_source = Some(PublishedSourceExpectation::File {
        entry_ref: entry_ref.clone(), expected_revision: expected_revision.clone(), total_bytes: FILE_BYTES,
    });
    let request = TransferEnqueueRequest { operation_id: prepared.operation_id.clone(),
        chunk_bytes: yichen_transfer::select_new_transfer_chunk_bytes(FILE_BYTES, Default::default()).unwrap(),
        resource: TransferResourceRequest::FileDownload { entry_ref, expected_revision, receiver: prepared.receiver.clone() } };
    request.validate().unwrap();
    let mut facts = Recovery::default();
    facts.apply(Event::Prepared { preparation: prepared }).unwrap();
    facts.apply(Event::EnqueueIntent { request }).unwrap();
    facts
}

fn bound() -> Recovery {
    let mut facts = enqueued();
    let prepared = facts.preparation.as_ref().unwrap();
    let enqueue = facts.enqueue_request.as_ref().unwrap();
    let TransferResourceRequest::FileDownload { entry_ref, expected_revision, .. } = &enqueue.resource else {
        panic!("published file enqueue fixture");
    };
    let descriptor = UnifiedTransferDescriptor { identity: canonical_transfer_identity(&prepared.source_id,
        &prepared.actor, &prepared.operation_id).unwrap(), direction: TransferDirection::Download,
        source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: entry_ref.clone(),
            version: expected_revision.clone(), binding_generation: 7 }, sink: prepared.receiver.destination.clone(),
        total_bytes: FILE_BYTES, chunk_bytes: enqueue.chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: None };
    let context = AuthenticatedTransferContext { source_id: prepared.source_id.clone(), actor: prepared.actor.clone(),
        session_binding: "original-authenticated-session".into(), connection_epoch: 1 };
    facts.apply(Event::Bound { descriptor, context, userdata_prepared_fingerprint: None }).unwrap();
    facts
}

fn verify_original_body(facts: &mut Recovery) -> String {
    let data = vec![7; FILE_BYTES as usize];
    let chunk_bytes = facts.descriptor.as_ref().unwrap().chunk_bytes as usize;
    assert_eq!(data.chunks(chunk_bytes).len(), 2, "full original chunk and short tail");
    for (index, bytes) in data.chunks(chunk_bytes).enumerate() {
        let chunk = VerifiedTransferChunk { offset: (index * chunk_bytes) as u64, length: bytes.len() as u32,
            sha256: yichen_transfer::integrity::sha256(bytes) };
        facts.apply(Event::Verified { chunk }).unwrap();
    }
    yichen_transfer::integrity::sha256(&data)
}

#[test]
fn enqueue_ack_loss_uses_the_original_shared_identity_without_a_new_enqueue() {
    let facts = enqueued();
    let prepared = facts.preparation.as_ref().unwrap();
    let original = OriginalReceiverResume::from_original(&facts, &state(&facts)).unwrap().unwrap();
    assert!(original.descriptor.is_none() && !original.query_only);
    assert_eq!(original.identity, canonical_transfer_identity(&prepared.source_id, &prepared.actor,
        &prepared.operation_id).unwrap());
    assert_eq!(original.prepared, *prepared);
    assert_eq!(facts.enqueue_request.as_ref().unwrap().operation_id, prepared.operation_id);
    assert!(facts.descriptor.is_none(), "discovery is correlation only; only a real ticket can bind a descriptor");
    let mut bad_request = facts.enqueue_request.as_ref().unwrap().clone();
    let TransferResourceRequest::FileDownload { entry_ref, .. } = &mut bad_request.resource else { unreachable!() };
    *entry_ref = "source-object".into();
    assert!(bad_request.validate().is_err(), "legacy generic fixture id is not an opaque file reference");
    let mut another_actor = prepared.actor.clone();
    let TransferActor::ServerMember { member_id, .. } = &mut another_actor else { unreachable!() };
    *member_id = "another-member".into();
    assert_ne!(original.identity, canonical_transfer_identity(&prepared.source_id, &another_actor,
        &prepared.operation_id).unwrap());
}

#[test]
fn original_selector_replay_does_not_reinterpret_the_later_published_binding_as_a_new_request() {
    let mut prepared = receiver_fixture();
    prepared.published_source = Some(PublishedSourceExpectation::File { entry_ref: "b".repeat(64),
        expected_revision: "v1".into(), total_bytes: 8 });
    let request = original_request(&prepared);
    assert!(request.source.is_none() && request.expected_sha256.is_none());
    assert_eq!(request.total_bytes, Some(8));
    assert_eq!(request.published_source, prepared.published_source.as_ref());
    prepared.published_source = Some(PublishedSourceExpectation::UserData { component_id: "example.component".into(),
        instance_id: "original-instance".into(), client_session_id: "original-client-session".into(),
        relative_path: "data.bin".into(), operation: yichen_contracts::ComponentUserDataDownloadOperation::Read,
        operation_id: prepared.operation_id.clone() });
    prepared.expected_sha256 = Some("c".repeat(64));
    let request = original_request(&prepared);
    assert!(request.source.is_none() && request.total_bytes.is_none() && request.expected_sha256.is_none(),
        "userdata's Bound observed size/SHA cannot replace its original unconstrained selector expectation");
    assert_eq!(request.published_source, prepared.published_source.as_ref());
}

#[test]
fn all_verified_without_commit_intent_still_gets_one_original_recovery_turn() {
    let mut facts = bound();
    let sha256 = verify_original_body(&mut facts);
    assert_eq!(remaining_verified_bytes(facts.descriptor.as_ref().unwrap(), &facts.chunks), Ok(0));
    assert!(facts.commit_sha256.is_none());
    let original = OriginalReceiverResume::from_original(&facts, &state(&facts)).unwrap().unwrap();
    assert!(!original.query_only, "the no-commit crash gap must not be permanently excluded as already complete");
    facts.apply(Event::CommitIntent { sha256 }).unwrap();
    let original = OriginalReceiverResume::from_original(&facts, &state(&facts)).unwrap().unwrap();
    assert!(original.query_only, "a known original intent does not authorize another body or new operation");
}

#[test]
fn session_retry_suppression_never_erases_original_effect_or_pause_facts() {
    let mut facts = bound();
    let mut side = state(&facts);
    side.auto_resume_failed_session_sha256 = Some(session_fingerprint("actual-session-one"));
    assert!(automatic_body_suppressed(&side, "actual-session-one", false));
    assert!(!automatic_body_suppressed(&side, "actual-session-two", false));
    assert!(!automatic_body_suppressed(&side, "actual-session-one", true));
    side.paused = true;
    assert!(OriginalReceiverResume::from_original(&facts, &side).unwrap().is_none());
    side.paused = false;
    let sha256 = verify_original_body(&mut facts);
    facts.apply(Event::CommitIntent { sha256 }).unwrap();
    assert!(OriginalReceiverResume::from_original(&facts, &side).unwrap().unwrap().query_only);
    assert!(facts.commit_sha256.is_some() && !facts.dispatched && facts.receipt.is_none());
    assert!(!automatic_body_suppressed(&side, "actual-session-two", false));
    assert!(query_only(&facts), "a new session only unlocks an attempt, never the original unknown-effect contract");
}

#[test]
fn existing_eight_kib_slots_read_legacy_state_and_bound_the_new_suppression_fact() {
    use super::super::{journal::RecordError, maintenance::{SlotStorage, StateFile, SLOT_BYTES, STATE_BYTES}};
    struct Slots(Vec<u8>);
    impl SlotStorage for Slots {
        fn length(&self) -> Result<u64, RecordError> { Ok(self.0.len() as u64) }
        fn read(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
            self.0.get(offset as usize..offset as usize + length as usize).map(<[u8]>::to_vec).ok_or(RecordError::Unavailable)
        }
        fn write_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
            let end = offset as usize + bytes.len(); self.0.resize(self.0.len().max(end), 0);
            self.0[offset as usize..end].copy_from_slice(bytes); Ok(())
        }
    }
    let id = "a".repeat(64);
    let payload = serde_json::to_vec(&serde_json::json!({ "record_id":id, "paused":false, "disconnected_since":100 })).unwrap();
    let mut old = vec![0; STATE_BYTES as usize];
    old[..8].copy_from_slice(b"YCRSTA01");
    old[8..16].copy_from_slice(&1_u64.to_le_bytes());
    old[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    old[52..52 + payload.len()].copy_from_slice(&payload);
    let mut digest = Sha256::new(); digest.update(&old[..20]); digest.update(&old[52..SLOT_BYTES]);
    old[20..52].copy_from_slice(&digest.finalize());
    let mut side = StateFile::recover(Slots(old), &id).unwrap();
    assert_eq!(side.state().disconnected_since, Some(100));
    assert!(side.state().auto_resume_failed_session_sha256.is_none());
    let mut next = side.state().clone(); next.auto_resume_failed_session_sha256 = Some(session_fingerprint("real-session"));
    side.store(next).unwrap();
    let mut invalid = side.state().clone(); invalid.auto_resume_failed_session_sha256 = Some("not-a-session-sha".into());
    assert_eq!(side.store(invalid), Err(RecordError::Invalid));
    let stored = side.into_storage(); assert_eq!(stored.0.len() as u64, STATE_BYTES);
    let side = StateFile::recover(stored, &id).unwrap();
    assert_eq!(side.state().disconnected_since, Some(100));
    assert!(automatic_body_suppressed(side.state(), "real-session", false));
}

#[test]
fn original_record_identity_wins_and_unaccepted_or_retired_records_do_not_auto_dispatch() {
    let prepared = receiver_fixture();
    let mut unaccepted = Recovery::default();
    unaccepted.apply(Event::Prepared { preparation: prepared }).unwrap();
    assert!(OriginalReceiverResume::from_original(&unaccepted, &state(&unaccepted)).unwrap().is_none());
    let mut facts = bound();
    facts.descriptor.as_mut().unwrap().identity.transfer_id = "already-bound-original-id".into();
    assert_eq!(OriginalReceiverResume::from_original(&facts, &state(&facts)).unwrap().unwrap().identity.transfer_id,
        "already-bound-original-id");
    let mut substituted = state(&facts); substituted.record_id = "f".repeat(64);
    assert!(matches!(OriginalReceiverResume::from_original(&facts, &substituted), Err(CoreError::Conflict)));
    facts.apply(Event::RetireIntent { disconnected_since: 1,
        decided_at: 1 + yichen_transfer::core::DISCONNECTION_RETENTION_MS }).unwrap();
    assert!(OriginalReceiverResume::from_original(&facts, &state(&facts)).unwrap().is_none());
    facts.apply(Event::Retired).unwrap();
    assert!(OriginalReceiverResume::from_original(&facts, &state(&facts)).unwrap().is_none());
}
