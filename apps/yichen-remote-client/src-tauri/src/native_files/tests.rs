use super::journal::{Journal, RecordError, RecordStorage, MAX_PAYLOAD};
use super::maintenance::{MaintenanceRecovery, SlotStorage, State, StateFile, STATE_BYTES};
use super::recovery::{Entity, Event, Preparation, Recovery, Selection};
use super::record::{ReceiverRecord, ResumeOwner};
use yichen_contracts::{AuthenticatedTransferContext, TransferActor, TransferChecksumAlgorithm,
    TransferDirection, TransferObjectRef, TransferReceiverIntent, UnifiedTransferDescriptor,
    UnifiedTransferIdentity, VerifiedTransferChunk};

#[derive(Default)]
struct MemoryFile { bytes: Vec<u8>, fail_after_write: bool, writes: usize, reads: usize }
impl RecordStorage for MemoryFile {
    fn length(&self) -> Result<u64, RecordError> { Ok(self.bytes.len() as u64) }
    fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        self.reads += 1;
        self.bytes.get(offset as usize..offset as usize + length as usize)
            .map(<[u8]>::to_vec).ok_or(RecordError::Unavailable)
    }
    fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        assert_eq!(offset as usize, self.bytes.len());
        self.writes += 1;
        self.bytes.extend_from_slice(bytes);
        if self.fail_after_write { Err(RecordError::Unavailable) } else { Ok(()) }
    }
}

impl SlotStorage for MemoryFile {
    fn length(&self) -> Result<u64, RecordError> { RecordStorage::length(self) }
    fn read(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        RecordStorage::read_exact(self, offset, length)
    }
    fn write_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        self.writes += 1;
        let end = offset as usize + bytes.len();
        self.bytes.resize(self.bytes.len().max(end), 0);
        self.bytes[offset as usize..end].copy_from_slice(bytes);
        if self.fail_after_write { Err(RecordError::Unavailable) } else { Ok(()) }
    }
}

#[test]
fn passive_record_is_linear_bounded_and_preserves_exact_events() {
    let mut journal = Journal::create(MemoryFile::default()).unwrap();
    for index in 0u64..1024 { journal.append(&index).unwrap(); }
    let storage = journal.into_storage();
    assert_eq!(storage.reads, 0);
    assert_eq!(storage.writes, 1024);
    let mut expected = 0;
    let recovered = Journal::recover::<u64>(storage, |actual| {
        assert_eq!(actual, expected); expected += 1; Ok(())
    }).unwrap().into_storage();
    assert_eq!(expected, 1024);
    assert_eq!(recovered.reads, 2048);
    let mut journal = Journal::create(MemoryFile::default()).unwrap();
    assert_eq!(journal.append(&"x".repeat(MAX_PAYLOAD)), Err(RecordError::Limited));
    assert_eq!(journal.into_storage().writes, 0);
}

#[test]
fn passive_record_torn_tail_corruption_and_reorder_are_quarantined() {
    let mut journal = Journal::create(MemoryFile::default()).unwrap();
    journal.append(&1u64).unwrap(); journal.append(&2u64).unwrap();
    let original = journal.into_storage().bytes;
    for length in [0, 1, 83, 84, original.len() - 1] {
        let storage = MemoryFile { bytes: original[..length].to_vec(), ..Default::default() };
        assert!(matches!(Journal::recover::<u64>(storage, |_| Ok(())), Err(RecordError::Quarantined)));
    }
    for offset in [0, 8, 16, 20, 52, 84, 93] {
        let mut bytes = original.clone(); bytes[offset] ^= 1;
        assert!(matches!(Journal::recover::<u64>(MemoryFile { bytes, ..Default::default() }, |_| Ok(())),
            Err(RecordError::Quarantined)));
    }
}

#[test]
fn passive_record_lost_sync_reply_never_retries_in_the_same_owner() {
    let storage = MemoryFile { fail_after_write: true, ..Default::default() };
    let mut journal = Journal::create(storage).unwrap();
    assert_eq!(journal.append(&"dispatch"), Err(RecordError::Unavailable));
    assert_eq!(journal.append(&"dispatch"), Err(RecordError::Quarantined));
    let storage = journal.into_storage(); assert_eq!(storage.writes, 1);
    let mut events = Vec::new();
    Journal::recover::<String>(storage, |event| { events.push(event); Ok(()) }).unwrap();
    assert_eq!(events, ["dispatch"]);
}

#[test]
fn passive_connection_state_is_fixed_size_idempotent_and_torn_newer_slot_blocks_cleanup() {
    let state = State { record_id: "a".repeat(64), paused: false, disconnected_since: Some(1),
        auto_resume_failed_session_sha256: None };
    let mut file = StateFile::create(MemoryFile::default(), state.clone()).unwrap();
    file.store(state.clone()).unwrap();
    for index in 0..1024 {
        file.store(State { disconnected_since: if index % 2 == 0 { None } else { Some(1) }, ..state.clone() }).unwrap();
    }
    let storage = file.into_storage();
    assert_eq!(storage.bytes.len() as u64, STATE_BYTES);
    assert_eq!(storage.writes, 1025);
    let file = StateFile::recover(storage, &state.record_id).unwrap();
    assert!(file.state().retirement_due(12 * 60 * 60 * 1000 + 1));
    let mut storage = file.into_storage();
    storage.bytes[100] ^= 1;
    assert!(matches!(StateFile::recover(storage, &state.record_id), Err(RecordError::Quarantined)));
    let paused = State { paused: true, ..state };
    assert!(!paused.retirement_due(u64::MAX));
}

fn preparation(total_bytes: u64) -> Preparation {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let parent_path_native = "C:\\owned-fixture".encode_utf16().collect();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let parent_path_native = b"/owned-fixture".to_vec();
    Preparation {
        record_id: "a".repeat(64), operation_id: "operation".into(), source_id: "source".into(),
        actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
        receiver: TransferReceiverIntent { preparation_id: "preparation".into(), device_id: "device".into(),
            storage_owner: "local-person".into(), destination: object("destination") },
        source: Some(object("source-file")), published_source: None, total_bytes: Some(total_bytes), expected_sha256: None,
        purpose: super::recovery::DestinationPurpose::UserSelected,
        selection: Selection { parent_path_native, parent: fixture_entity(1),
            file_name: "download.bin".into(), private_directory_name: "private-stage".into(),
            private_directory: fixture_entity(2), staging_name: "stage.bin".into(),
            staging: fixture_entity(3) },
    }
}

fn fixture_entity(id: u8) -> Entity {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    { Entity { volume: 1, id: [id; 16], birth: 1 } }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    { Entity::fixture(1, u64::from(id)) }
}

#[test]
fn passive_recovery_locator_keeps_its_actual_platform_profile() {
    let prepared = preparation(4);
    let selection = serde_json::to_value(&prepared.selection).unwrap();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        assert!(selection.get("parent_path_utf16").is_some());
        assert!(selection.get("parent_path_unix_bytes").is_none());
        assert_eq!(selection["parent"].as_object().unwrap().len(), 3);
        assert_eq!(selection["parent"]["volume"], 1);
        assert_eq!(selection["parent"]["id"], serde_json::to_value([1u8; 16]).unwrap());
        assert_eq!(selection["parent"]["birth"], 1);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        assert!(selection.get("parent_path_unix_bytes").is_some());
        assert!(selection.get("parent_path_utf16").is_none());
        assert_eq!(selection["parent"]["profile"], "unix_device_inode");
        assert!(selection["parent"].get("volume").is_none());
        assert!(selection["parent"].get("id").is_none());
    }
    let recovered: Selection = serde_json::from_value(selection).unwrap();
    assert_eq!(recovered, prepared.selection);
}

fn object(id: &str) -> TransferObjectRef {
    TransferObjectRef { domain: "system.local_file_manager".into(), object_id: id.into(), version: "version".into(), binding_generation: 1 }
}

fn binding(prepared: &Preparation, chunk_bytes: u32) -> Event {
    Event::Bound { descriptor: UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity { protocol_version: 1, source_id: prepared.source_id.clone(),
            transfer_id: "original-task".into(), idempotency_key: prepared.operation_id.clone() },
        direction: TransferDirection::Download, source: prepared.source.clone().unwrap(), sink: prepared.receiver.destination.clone(),
        total_bytes: prepared.total_bytes.unwrap(), chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: prepared.expected_sha256.clone() },
        context: AuthenticatedTransferContext { source_id: prepared.source_id.clone(), actor: prepared.actor.clone(),
            session_binding: "session".into(), connection_epoch: 1 }, userdata_prepared_fingerprint: None }
}

#[test]
fn passive_receiver_rejects_new_destination_and_incomplete_commit_or_accepted_retirement() {
    let prepared = preparation(4);
    let mut recovery = Recovery::default();
    recovery.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    let mut wrong = binding(&prepared, 4);
    if let Event::Bound { descriptor, .. } = &mut wrong { descriptor.sink.object_id = "different".into(); }
    assert_eq!(recovery.apply(wrong), Err(RecordError::Invalid));
    recovery.apply(binding(&prepared, 4)).unwrap();
    assert_eq!(recovery.apply(Event::CommitIntent { sha256: "a".repeat(64) }), Err(RecordError::Invalid));
    recovery.apply(Event::Verified { chunk: VerifiedTransferChunk { offset: 0, length: 4, sha256: "a".repeat(64) } }).unwrap();
    recovery.apply(Event::CommitIntent { sha256: "a".repeat(64) }).unwrap();
    assert!(!recovery.retirement_allowed());
    assert_eq!(recovery.apply(Event::RetireIntent { disconnected_since: 1, decided_at: u64::MAX }), Err(RecordError::Invalid));
    assert_eq!(recovery.apply(Event::Dispatch), Err(RecordError::Invalid));
}

#[test]
fn original_enqueue_intent_preserves_chunk_and_receiver_across_unknown_acceptance() {
    use yichen_contracts::{TransferEnqueueRequest, TransferResourceRequest};
    let mut prepared = preparation(4);
    prepared.source.as_mut().unwrap().object_id = "b".repeat(64);
    let request = TransferEnqueueRequest { operation_id: prepared.operation_id.clone(), chunk_bytes: 4,
        resource: TransferResourceRequest::FileDownload { entry_ref: prepared.source.as_ref().unwrap().object_id.clone(),
            expected_revision: prepared.source.as_ref().unwrap().version.clone(), receiver: prepared.receiver.clone() } };
    let mut recovery = Recovery::default();
    recovery.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    recovery.apply(Event::EnqueueIntent { request: request.clone() }).unwrap();
    assert_eq!(recovery.enqueue_request.as_ref(), Some(&request));
    assert_eq!(recovery.apply(Event::EnqueueIntent { request }), Err(RecordError::Invalid));
    assert_eq!(recovery.apply(binding(&prepared, 8)), Err(RecordError::Invalid));
    recovery.apply(binding(&prepared, 4)).unwrap();
}

#[test]
fn published_file_first_bound_freezes_actual_generation_once_and_rejects_wrong_context_or_object() {
    use super::receiver_expectation::PublishedSourceExpectation;
    use yichen_contracts::{TransferEnqueueRequest, TransferResourceRequest};
    let mut prepared = preparation(4);
    prepared.source = None;
    prepared.published_source = Some(PublishedSourceExpectation::File { entry_ref: "b".repeat(64),
        expected_revision: "published-revision".into(), total_bytes: 4 });
    let request = TransferEnqueueRequest { operation_id: prepared.operation_id.clone(), chunk_bytes: 4,
        resource: TransferResourceRequest::FileDownload { entry_ref: "b".repeat(64),
            expected_revision: "published-revision".into(), receiver: prepared.receiver.clone() } };
    let mut recovery = Recovery::default();
    recovery.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    recovery.apply(Event::EnqueueIntent { request }).unwrap();
    assert!(recovery.preparation.as_ref().unwrap().source.is_none());
    let actual_source = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "b".repeat(64),
        version: "published-revision".into(), binding_generation: 23 };
    let mut exact = prepared.clone(); exact.source = Some(actual_source.clone());
    let accepted = binding(&exact, 4);
    for change in 0..7 {
        let mut wrong = accepted.clone();
        let Event::Bound { descriptor, context, .. } = &mut wrong else { unreachable!() };
        match change {
            0 => descriptor.source.object_id = "c".repeat(64),
            1 => descriptor.source.version = "different-revision".into(),
            2 => descriptor.total_bytes = 3,
            3 => descriptor.identity.idempotency_key = "new-operation".into(),
            4 => context.actor = TransferActor::ServerMember { member_id: "other-member".into(), device_id: "device".into() },
            5 => context.source_id = "another-host".into(),
            _ => descriptor.sink.object_id = "another-receiver".into(),
        }
        assert_eq!(recovery.validate(&wrong), Err(RecordError::Invalid));
    }
    recovery.apply(accepted.clone()).unwrap();
    assert_eq!(recovery.preparation.as_ref().unwrap().source.as_ref(), Some(&actual_source));
    assert_eq!(recovery.preparation.as_ref().unwrap().total_bytes, Some(4));
    let mut another_generation = accepted;
    let Event::Bound { descriptor, .. } = &mut another_generation else { unreachable!() };
    descriptor.source.binding_generation = 24;
    assert_eq!(recovery.apply(another_generation), Err(RecordError::Invalid));
}

fn userdata_preparation(operation: yichen_contracts::ComponentUserDataDownloadOperation)
    -> (Preparation, yichen_contracts::TransferEnqueueRequest) {
    use super::{receiver_expectation::PublishedSourceExpectation, recovery::DestinationPurpose};
    use yichen_contracts::{TransferEnqueueRequest, TransferResourceRequest};
    let mut prepared = preparation(0);
    let result_id = "c".repeat(64);
    prepared.source = None; prepared.total_bytes = None;
    prepared.published_source = Some(PublishedSourceExpectation::UserData { component_id: "author.component".into(),
        instance_id: "instance".into(), client_session_id: "client-session".into(), relative_path: "document.json".into(),
        operation, operation_id: prepared.operation_id.clone() });
    prepared.purpose = DestinationPurpose::PrivateUserDataResult { result_id: result_id.clone(),
        component_id: "author.component".into(), relative_path: "document.json".into(), operation };
    prepared.selection.file_name = format!("{result_id}.body");
    let request = TransferEnqueueRequest { operation_id: prepared.operation_id.clone(), chunk_bytes: 32_768,
        resource: TransferResourceRequest::ComponentUserDataDownload { component_id: "author.component".into(),
            instance_id: "instance".into(), client_session_id: "client-session".into(), relative_path: "document.json".into(),
            operation, receiver: prepared.receiver.clone() } };
    (prepared, request)
}

#[test]
fn userdata_first_bound_freezes_actual_source_and_host_preparation_only_for_the_original_request() {
    use yichen_contracts::{ComponentUserDataDownloadOperation, TransferResourceRequest};
    let (prepared, request) = userdata_preparation(ComponentUserDataDownloadOperation::Read);
    let mut facts = Recovery::default();
    facts.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    assert!(facts.preparation.as_ref().unwrap().source.is_none());
    assert!(facts.preparation.as_ref().unwrap().total_bytes.is_none());
    for change in 0..7 {
        let mut wrong = request.clone();
        let TransferResourceRequest::ComponentUserDataDownload { component_id, instance_id, client_session_id,
            relative_path, operation, receiver } = &mut wrong.resource else { unreachable!() };
        match change {
            0 => *component_id = "other.component".into(), 1 => *instance_id = "other-instance".into(),
            2 => *client_session_id = "other-client-session".into(), 3 => *relative_path = "other.json".into(),
            4 => *operation = ComponentUserDataDownloadOperation::List,
            5 => receiver.destination.object_id = "other-receiver".into(), _ => wrong.operation_id = "new-operation".into(),
        }
        assert_eq!(facts.validate(&Event::EnqueueIntent { request: wrong }), Err(RecordError::Invalid));
    }
    facts.apply(Event::EnqueueIntent { request }).unwrap();
    let mut actual = prepared.clone();
    let empty_sha256 = yichen_transfer::integrity::sha256(&[]);
    actual.source = Some(TransferObjectRef { domain: "component.user_data".into(), object_id: "real-snapshot".into(),
        version: empty_sha256.clone(), binding_generation: 29 });
    actual.total_bytes = Some(0); actual.expected_sha256 = Some(empty_sha256.clone());
    let mut accepted = binding(&actual, 32_768);
    let Event::Bound { userdata_prepared_fingerprint, .. } = &mut accepted else { unreachable!() };
    *userdata_prepared_fingerprint = Some("e".repeat(64));
    for change in 0..7 {
        let mut wrong = accepted.clone();
        let Event::Bound { descriptor, context, userdata_prepared_fingerprint } = &mut wrong else { unreachable!() };
        match change {
            0 => *userdata_prepared_fingerprint = None, 1 => *userdata_prepared_fingerprint = Some("invalid".into()),
            2 => descriptor.total_bytes = 245_761, 3 => descriptor.expected_sha256 = Some("a".repeat(64)),
            4 => context.actor = TransferActor::ServerMember { member_id: "other-member".into(), device_id: "device".into() },
            5 => descriptor.source.binding_generation = 0, _ => context.source_id = "other-host".into(),
        }
        assert_eq!(facts.validate(&wrong), Err(RecordError::Invalid));
    }
    facts.apply(accepted.clone()).unwrap();
    assert_eq!(facts.preparation.as_ref().unwrap().source, actual.source);
    assert_eq!(facts.preparation.as_ref().unwrap().total_bytes, Some(0));
    assert_eq!(facts.userdata_prepared_fingerprint.as_deref(), Some("e".repeat(64).as_str()));
    assert_eq!(facts.apply(accepted), Err(RecordError::Invalid));
    // These are passive contract facts only; empty Ready binds a descriptor
    // and the actual empty digest, whereas Missing has no descriptor at all.
    facts.apply(Event::CommitIntent { sha256: empty_sha256 }).unwrap();
    assert!(facts.userdata_missing.is_none());
}

#[test]
fn userdata_missing_is_an_original_read_terminal_fact_not_a_zero_byte_task_or_future_authority() {
    use yichen_contracts::ComponentUserDataDownloadOperation;
    let (prepared, request) = userdata_preparation(ComponentUserDataDownloadOperation::Read);
    let mut record = ReceiverRecord::create(MemoryFile::default(), prepared.clone()).unwrap();
    record.append(Event::EnqueueIntent { request: request.clone() }).unwrap();
    assert_eq!(record.facts().validate(&Event::UserDataMissing { request_fingerprint: "f".repeat(64) }), Err(RecordError::Invalid));
    let fingerprint = request.fingerprint().unwrap();
    record.append(Event::UserDataMissing { request_fingerprint: fingerprint.clone() }).unwrap();
    let facts = record.facts();
    assert_eq!(facts.userdata_missing.as_ref(), Some(&fingerprint));
    assert!(facts.descriptor.is_none() && facts.chunks.is_empty() && facts.acceptance.is_none() && facts.receipt.is_none());
    assert!(!facts.retirement_allowed());
    assert_eq!(facts.validate(&Event::CommitIntent { sha256: "d".repeat(64) }), Err(RecordError::Invalid));
    assert_eq!(facts.validate(&Event::EnqueueIntent { request }), Err(RecordError::Invalid));
    let recovered = ReceiverRecord::recover(record.into_storage(), ResumeOwner { record_id: &prepared.record_id,
        source_id: &prepared.source_id, actor: &prepared.actor, storage_owner: &prepared.receiver.storage_owner }).unwrap();
    assert_eq!(recovered.facts().userdata_missing.as_ref(), Some(&fingerprint));
    // These passive facts cannot authorize reads or physical removal. The
    // production observer still requires fresh authenticated Missing + held IO.
    let (prepared, request) = userdata_preparation(ComponentUserDataDownloadOperation::List);
    let mut listed = Recovery::default();
    listed.apply(Event::Prepared { preparation: prepared }).unwrap();
    listed.apply(Event::EnqueueIntent { request: request.clone() }).unwrap();
    assert_eq!(listed.validate(&Event::UserDataMissing { request_fingerprint: request.fingerprint().unwrap() }), Err(RecordError::Invalid));
}

#[test]
fn host_confirmation_requires_completed_original_task_and_exact_native_receipt() {
    use yichen_contracts::{TransferCommitReceipt, TransferCommitStatus, TransferManagementResponse,
        TransferReceivedStreamClaims, TransferReceiverCommitAcceptance, TransferTaskCategory,
        TransferTaskStatus, UnifiedTransferState};
    let prepared = preparation(4);
    let mut facts = Recovery::default();
    facts.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    facts.apply(binding(&prepared, 4)).unwrap();
    facts.apply(Event::Verified { chunk: VerifiedTransferChunk { offset: 0, length: 4, sha256: "a".repeat(64) } }).unwrap();
    facts.apply(Event::CommitIntent { sha256: "a".repeat(64) }).unwrap();
    let descriptor = facts.descriptor.clone().unwrap();
    let acceptance = TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims {
        protocol_version: 1, descriptor: descriptor.clone(), context: facts.context.clone().unwrap(),
        ticket_id: "ticket".into(), receiver: prepared.receiver.clone(), sha256: "a".repeat(64) },
        accepted_revision: 1, accepted_at_unix_ms: 1 };
    facts.apply(Event::Accepted { acceptance: acceptance.clone() }).unwrap();
    facts.apply(Event::Dispatch).unwrap();
    let receipt = TransferCommitReceipt { identity: descriptor.identity.clone(), status: TransferCommitStatus::Committed,
        object: descriptor.sink.clone(), storage_owner: prepared.receiver.storage_owner.clone(), actor: prepared.actor.clone(),
        size_bytes: 4, sha256: "a".repeat(64), receipt_id: prepared.operation_id.clone() };
    facts.apply(Event::Receipt { receipt: receipt.clone(), entity: prepared.selection.staging.clone() }).unwrap();
    let task = TransferTaskStatus { identity: descriptor.identity.clone(), category: TransferTaskCategory::File,
        direction: descriptor.direction, state: UnifiedTransferState::Completed, total_bytes: 4, verified_bytes: 4,
        sent_bytes: 4, accepted_sequence: 1, revision: 3, display_name: None, owner: None, can_cancel: false, error: None };
    let reply = TransferManagementResponse::Task { task, acceptance: Some(acceptance), receipt: Some(receipt) };
    facts.confirm_response(&reply).unwrap();
    for change in 0..4 {
        let mut wrong = reply.clone();
        let TransferManagementResponse::Task { task, receipt, acceptance } = &mut wrong else { unreachable!() };
        match change {
            0 => task.state = UnifiedTransferState::EffectUncertain,
            1 => task.identity.transfer_id = "another-task".into(),
            2 => receipt.as_mut().unwrap().object.version = "another-entity-revision".into(),
            _ => acceptance.as_mut().unwrap().claims.receiver.storage_owner = "another-owner".into(),
        }
        assert_eq!(facts.confirm_response(&wrong), Err(RecordError::Invalid));
    }
    assert!(!facts.confirmed);
    facts.apply(Event::HostConfirmed).unwrap();
    assert!(facts.confirmed);
    facts.confirm_response(&reply).unwrap();
    assert_eq!(facts.apply(Event::Dispatch), Err(RecordError::Invalid));
}

#[test]
fn only_original_pixel_appearance_metadata_can_prepare_a_cache_purpose() {
    use sha2::{Digest, Sha256};
    use yichen_contracts::{TransferEnqueueRequest, TransferResourceRequest};
    let mut prepared = preparation(4);
    let id = "c".repeat(64);
    prepared.purpose = super::recovery::DestinationPurpose::PrivateAppearanceCache { cache_object_id: id.clone() };
    prepared.selection.file_name = format!("{id}.body");
    assert_eq!(prepared.validate(), Err(RecordError::Invalid));
    prepared.source.as_mut().unwrap().domain = "pixel.appearance".into();
    prepared.source.as_mut().unwrap().version = "d".repeat(64);
    prepared.expected_sha256 = Some(prepared.source.as_ref().unwrap().version.clone());
    prepared.source.as_mut().unwrap().object_id = format!("{:x}", Sha256::digest(serde_json::to_vec(
        &(&prepared.source_id, "target-member", "appearance-version", "asset-id")).unwrap()));
    prepared.validate().unwrap();
    let request = TransferEnqueueRequest { operation_id: prepared.operation_id.clone(), chunk_bytes: 4,
        resource: TransferResourceRequest::AppearanceDownload { member_id: "target-member".into(),
            version: "appearance-version".into(), asset_id: "asset-id".into(), receiver: prepared.receiver.clone() } };
    let mut recovery = Recovery::default();
    recovery.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    let mut changed = request.clone();
    if let TransferResourceRequest::AppearanceDownload { member_id, .. } = &mut changed.resource { *member_id = "another-member".into(); }
    assert_eq!(recovery.apply(Event::EnqueueIntent { request: changed }), Err(RecordError::Invalid));
    recovery.apply(Event::EnqueueIntent { request }).unwrap();
    recovery.apply(binding(&prepared, 4)).unwrap();
    prepared.source.as_mut().unwrap().domain = "arbitrary.remote.domain".into();
    assert_eq!(prepared.validate(), Err(RecordError::Invalid));
}

#[test]
fn maximum_original_chunk_metadata_and_terminal_reserve_fit_without_body_allocation() {
    let prepared = preparation(64 * 1024 * 1024 * 1024);
    let mut recovery = Recovery::default();
    recovery.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    recovery.apply(binding(&prepared, 1024 * 1024)).unwrap();
    let chunk = Event::Verified { chunk: VerifiedTransferChunk {
        offset: 64 * 1024 * 1024 * 1024 - 1024 * 1024, length: 1024 * 1024, sha256: "f".repeat(64) } };
    let chunk_frame = serde_json::to_vec(&chunk).unwrap().len() + 84;
    assert!(chunk_frame <= 256);
    // Every non-chunk variant is single-use. Eight maximum-size frames also
    // cover preparation, binding and all mutually exclusive terminal outcomes.
    let maximum = 65_536u64 * chunk_frame as u64 + 8 * (MAX_PAYLOAD as u64 + 84);
    assert!(maximum < super::journal::MAX_RECORD_BYTES);
    let mut too_small = Recovery::default();
    too_small.apply(Event::Prepared { preparation: prepared.clone() }).unwrap();
    assert_eq!(too_small.apply(binding(&prepared, 64 * 1024)), Err(RecordError::Limited));
    assert!(too_small.chunks.is_empty());
}

#[test]
fn passive_recovery_never_rebinds_original_record_to_a_new_authenticated_source() {
    let prepared = preparation(4);
    let record = ReceiverRecord::create(MemoryFile::default(), prepared.clone()).unwrap();
    let bytes = record.into_storage().bytes;
    let owner = || ResumeOwner { record_id: &prepared.record_id, source_id: &prepared.source_id,
        actor: &prepared.actor, storage_owner: &prepared.receiver.storage_owner };
    let restored = ReceiverRecord::recover(MemoryFile { bytes: bytes.clone(), ..Default::default() }, owner()).unwrap();
    assert_eq!(restored.facts().preparation.as_ref().unwrap(), &prepared);
    let mut wrong = owner(); wrong.source_id = "different-source";
    assert!(matches!(ReceiverRecord::recover(MemoryFile { bytes, ..Default::default() }, wrong), Err(RecordError::Quarantined)));
}

#[test]
fn lost_maintenance_state_requires_explicit_resume_without_discarding_original_byte_facts() {
    let prepared = preparation(4);
    let mut record = ReceiverRecord::create(MemoryFile::default(), prepared.clone()).unwrap();
    record.append(binding(&prepared, 4)).unwrap();
    record.append(Event::Verified { chunk: VerifiedTransferChunk { offset: 0, length: 4, sha256: "a".repeat(64) } }).unwrap();
    record.append(Event::CommitIntent { sha256: "a".repeat(64) }).unwrap();
    let recovered = ReceiverRecord::recover(record.into_storage(), ResumeOwner {
        record_id: &prepared.record_id, source_id: &prepared.source_id, actor: &prepared.actor,
        storage_owner: &prepared.receiver.storage_owner,
    }).unwrap();
    assert_eq!(recovered.facts().chunks.len(), 1);
    assert_eq!(recovered.facts().commit_sha256.as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
    assert!(!recovered.facts().retirement_allowed());
    assert!(matches!(StateFile::load_or_pause(MemoryFile::default(), &prepared.record_id).unwrap(),
        MaintenanceRecovery::ExplicitResumeRequired));
    // Explicit resume must still query this original commit intent. It cannot
    // use a missing pause file to replay the native effect or start a new task.
    assert_eq!(recovered.facts().validate(&Event::Dispatch), Err(RecordError::Invalid));
}
