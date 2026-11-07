use super::*;
use std::cell::Cell;
use yichen_contracts::TransferChecksumAlgorithm;

struct Fixture {
    root: PathBuf,
    state: DesktopComponentUserDataState,
    owner: NetworkComponentInstanceOwner,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "yichen-userdata-bulk-{}-{}",
            std::process::id(),
            NEXT_WRITE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("a".repeat(64))).unwrap();
        let state = DesktopComponentUserDataState::new(root.clone()).unwrap();
        let owner = NetworkComponentInstanceOwner {
            workspace_id: "userdata-workspace".into(),
            person_id: "b".repeat(64),
            device_id: "userdata-device".into(),
            member_id: Some("c".repeat(32)),
            client_session_id: "d".repeat(32),
            component_id: "yichen.entry_wordbook".into(),
        };
        Self { root, state, owner }
    }

    fn call(&self, path: &str, intent: UserDataBulkIntent) -> CapturedUserDataBulkCall {
        call_for(&self.owner, path, intent)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn identity() -> UnifiedTransferIdentity {
    UnifiedTransferIdentity {
        protocol_version: 1,
        source_id: "userdata-workspace".into(),
        transfer_id: "userdata-original-task".into(),
        idempotency_key: "f".repeat(32),
    }
}

fn call_for(
    owner: &NetworkComponentInstanceOwner,
    path: &str,
    intent: UserDataBulkIntent,
) -> CapturedUserDataBulkCall {
    CapturedUserDataBulkCall::from_captured_owner(
        &"a".repeat(64),
        "userdata-native-workspace",
        owner,
        &TransferActor::ServerMember {
            member_id: owner.member_id.clone().unwrap(),
            device_id: owner.device_id.clone(),
        },
        &identity(),
        &"e".repeat(32),
        path,
        intent,
    )
    .unwrap()
}

fn object(id: &str) -> TransferObjectRef {
    TransferObjectRef {
        domain: USER_DATA_BULK_DOMAIN.into(),
        object_id: id.into(),
        version: "owned-stage-version".into(),
        binding_generation: 1,
    }
}

fn prepared(
    call: CapturedUserDataBulkCall,
    bytes: &[u8],
) -> (
    PreparedUserDataBulkReplace,
    UnifiedTransferDescriptor,
    TransferCommitReceipt,
) {
    let sha256 = format!("{:x}", Sha256::digest(bytes));
    let descriptor = UnifiedTransferDescriptor {
        identity: call.identity.clone(),
        direction: TransferDirection::Upload,
        source: TransferObjectRef { version: sha256.clone(), ..object("owned-client-source") },
        sink: object("original-host-stage"),
        total_bytes: bytes.len() as u64,
        chunk_bytes: yichen_contracts::TRANSFER_CHUNK_BYTES,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha256.clone()),
    };
    let receipt = TransferCommitReceipt {
        identity: call.identity.clone(),
        status: TransferCommitStatus::Committed,
        object: descriptor.sink.clone(),
        storage_owner: call.host_storage_owner.clone(),
        actor: call.actor.clone(),
        size_bytes: bytes.len() as u64,
        sha256: sha256.clone(),
        receipt_id: call.identity.idempotency_key.clone(),
    };
    let prepared = PreparedUserDataBulkReplace::new(
        call,
        SourceSnapshot {
            object: descriptor.source.clone(),
            total_bytes: descriptor.total_bytes,
        },
        descriptor.sink.clone(),
        sha256,
    )
    .unwrap();
    (prepared, descriptor, receipt)
}

struct HeldSource {
    bytes: Vec<u8>,
    snapshot: SourceSnapshot,
    reads: usize,
    maximum_read: u32,
    descriptions: Cell<usize>,
    changed_after_read: bool,
}

impl HeldSource {
    fn new(bytes: Vec<u8>, object: TransferObjectRef) -> Self {
        let total_bytes = bytes.len() as u64;
        Self {
            bytes,
            snapshot: SourceSnapshot {
                object,
                total_bytes,
            },
            reads: 0,
            maximum_read: 0,
            descriptions: Cell::new(0),
            changed_after_read: false,
        }
    }
}

impl TransferSource for HeldSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.descriptions.set(self.descriptions.get() + 1);
        let mut snapshot = self.snapshot.clone();
        if self.changed_after_read && self.reads > 0 {
            snapshot.object.version = "changed-version".into();
        }
        Ok(snapshot)
    }

    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.snapshot.object {
            return Err(CoreError::Conflict);
        }
        self.reads += 1;
        self.maximum_read = self.maximum_read.max(length);
        Ok(self.bytes[offset as usize..offset as usize + length as usize].to_vec())
    }
}

fn collect(source: &mut dyn TransferSource) -> Vec<u8> {
    let snapshot = source.describe().unwrap();
    let mut result = Vec::new();
    while result.len() < snapshot.total_bytes as usize {
        let length = (snapshot.total_bytes - result.len() as u64)
            .min(u64::from(yichen_contracts::TRANSFER_CHUNK_BYTES)) as u32;
        result.extend(
            source
                .read_chunk(&snapshot.object, result.len() as u64, length)
                .unwrap(),
        );
    }
    result
}

#[test]
fn original_task_restores_server_member_scope_not_host_personal_workspace() {
    let fixture = Fixture::new();
    let call = fixture.call("saved.json", UserDataBulkIntent::AtomicReplace);
    let purpose = call.canonical_purpose();
    let CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding) = &purpose else { unreachable!() };
    assert_eq!(binding.host_personal_workspace_id, "userdata-native-workspace");
    assert_ne!(binding.host_personal_workspace_id, call.identity().source_id);
    let (_, descriptor, _) = prepared(call.clone(), b"original bytes");
    let restored = CapturedUserDataBulkCall::from_original_task(&purpose, &descriptor, call.actor(),
        "userdata-native-workspace").unwrap();
    assert_eq!(restored, call);
    let server_scope = MemberComponentDataScope::from_native_owner(&"a".repeat(64),
        &fixture.owner.workspace_id, fixture.owner.member_id.as_deref().unwrap(), &fixture.owner.component_id).unwrap();
    assert_eq!(restored.scope(), &server_scope);
    let personal_scope = MemberComponentDataScope::from_native_owner(&"a".repeat(64),
        "userdata-native-workspace", fixture.owner.member_id.as_deref().unwrap(), &fixture.owner.component_id).unwrap();
    assert_ne!(restored.scope(), &personal_scope);
    assert!(CapturedUserDataBulkCall::from_original_task(&purpose, &descriptor, call.actor(),
        &fixture.owner.workspace_id).is_err());
}

#[test]
fn original_download_facts_reproduce_the_actual_initial_ready_fingerprint_without_reading_again() {
    use yichen_contracts::{AuthenticatedTransferContext, ComponentUserDataDownloadOperation,
        RemoteRegistrationSecret, TransferEnqueueRequest, TransferReceiverIntent, TransferResourceRequest,
        TransferTaskBinding, TransferTaskCategory, TransferTaskStatus, TransferTaskTicket, UnifiedTransferState};
    let fixture = Fixture::new();
    let call = fixture.call("saved.json", UserDataBulkIntent::Read);
    let source = CapturedUserDataBulkSource::new(call.clone(), b"accepted bytes".to_vec()).unwrap();
    let destination = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "held-result".into(),
        version: "private-entity".into(), binding_generation: 1 };
    let request = TransferEnqueueRequest { operation_id: call.identity.idempotency_key.clone(),
        resource: TransferResourceRequest::ComponentUserDataDownload {
            component_id: fixture.owner.component_id.clone(), instance_id: call.originating_instance_id.clone(),
            client_session_id: fixture.owner.client_session_id.clone(), relative_path: call.relative_path.clone(),
            operation: ComponentUserDataDownloadOperation::Read, receiver: TransferReceiverIntent {
                preparation_id: "held-result-prepare".into(), device_id: fixture.owner.device_id.clone(),
                storage_owner: fixture.owner.person_id.clone(), destination: destination.clone() } }, chunk_bytes: 32 * 1024 };
    let descriptor = UnifiedTransferDescriptor { identity: call.identity.clone(), direction: TransferDirection::Download,
        source: source.object.clone(), sink: destination, total_bytes: source.bytes.len() as u64,
        chunk_bytes: request.chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(source.sha256.clone()) };
    let binding = TransferTaskBinding { descriptor: descriptor.clone(), context: AuthenticatedTransferContext {
        source_id: descriptor.identity.source_id.clone(), actor: call.actor.clone(), session_binding: "real-current-session".into(),
        connection_epoch: 1 }, expires_at_unix_ms: 2_000 };
    let ticket = TransferTaskTicket { ticket_id: "same-original-task-ticket".into(),
        bearer: RemoteRegistrationSecret::new("1".repeat(64)).unwrap(), expires_at_unix_ms: 1_000 };
    let task = TransferTaskStatus { identity: descriptor.identity.clone(), category: TransferTaskCategory::File,
        direction: descriptor.direction, state: UnifiedTransferState::Admitted, total_bytes: descriptor.total_bytes,
        verified_bytes: 0, sent_bytes: 0, accepted_sequence: 1, revision: 1, display_name: None, owner: None,
        can_cancel: true, error: None };
    let initial = source.ready_response(&request, binding.clone(), ticket.clone(), task.clone()).unwrap();
    let restored = CapturedUserDataBulkCall::from_original_task(&call.canonical_purpose(), &descriptor,
        &call.actor, &call.host_storage_owner).unwrap();
    assert_eq!(restored, call);
    let prepared_fingerprint = download_prepared_fingerprint(&restored, &descriptor.source, descriptor.total_bytes,
        descriptor.expected_sha256.as_deref().unwrap()).unwrap();
    assert_eq!(prepared_fingerprint, source.prepared_fingerprint);
    let recovered = ComponentUserDataPreparation::Ready { binding, ticket, task,
        request_fingerprint: request.fingerprint().unwrap(), prepared_fingerprint };
    recovered.validate_for(&request).unwrap();
    assert_eq!(recovered, initial);
    for changed in 0..3 {
        let mut descriptor = descriptor.clone();
        match changed {
            0 => descriptor.direction = TransferDirection::Upload,
            1 => descriptor.source.object_id = "other-original-source".into(),
            2 => descriptor.source.version = "2".repeat(64),
            _ => unreachable!(),
        }
        assert!(CapturedUserDataBulkCall::from_original_task(&call.canonical_purpose(), &descriptor,
            &call.actor, &call.host_storage_owner).and_then(|restored| download_prepared_fingerprint(
                &restored, &descriptor.source, descriptor.total_bytes, source.sha256())).is_err());
    }
}

#[test]
fn missing_empty_and_empty_listing_are_distinct_original_results() {
    let fixture = Fixture::new();
    let missing = fixture.call("missing.json", UserDataBulkIntent::Read);
    assert!(
        fixture
            .state
            .capture_member_bulk(missing)
            .unwrap()
            .is_none()
    );
    let empty = fixture.call("empty.json", UserDataBulkIntent::Read);
    fixture
        .state
        .atomic_replace_member(empty.scope(), empty.relative_path(), &[])
        .unwrap();
    let mut capture = fixture.state.capture_member_bulk(empty).unwrap().unwrap();
    assert_eq!(capture.describe().unwrap().total_bytes, 0);
    assert_eq!(capture.sha256(), format!("{:x}", Sha256::digest([])));
    assert!(collect(&mut capture).is_empty());
    let listing = fixture.call("missing-directory", UserDataBulkIntent::List);
    let mut capture = fixture.state.capture_member_bulk(listing).unwrap().unwrap();
    assert_eq!(collect(&mut capture), br#"{"entries":[]}"#);
}

#[test]
fn maximum_numeric_file_is_one_owned_raw_source_not_a_control_result() {
    let fixture = Fixture::new();
    let bytes = vec![255; MAX_FILE_BYTES];
    let call = fixture.call("maximum.json", UserDataBulkIntent::Read);
    fixture
        .state
        .atomic_replace_member(call.scope(), call.relative_path(), &bytes)
        .unwrap();
    let mut capture = fixture
        .state
        .capture_member_bulk(call.clone())
        .unwrap()
        .unwrap();
    assert_eq!(capture.describe().unwrap().total_bytes, 245_760);
    fixture
        .state
        .atomic_replace_member(call.scope(), call.relative_path(), b"later")
        .unwrap();
    assert_eq!(collect(&mut capture), bytes);
    let changed = fixture.state.capture_member_bulk(call).unwrap().unwrap();
    assert_ne!(
        changed.prepared_fingerprint(),
        capture.prepared_fingerprint()
    );
    let wrong = object("unrelated-operation");
    assert_eq!(capture.read_chunk(&wrong, 0, 1), Err(CoreError::Conflict));
    assert!(
        capture
            .read_chunk(&capture.object.clone(), u64::MAX, 1)
            .is_err()
    );
}

#[test]
fn maximum_listing_is_complete_sorted_and_remains_the_same_accepted_capture() {
    let fixture = Fixture::new();
    let call = fixture.call("", UserDataBulkIntent::List);
    let directory = call
        .scope()
        .user_data_root(&fixture.root, true)
        .unwrap()
        .unwrap();
    let names = (0..MAX_LIST_ENTRIES)
        .map(|index| format!("item-{index:04}-{}.json", "x".repeat(108)))
        .collect::<Vec<_>>();
    for name in names.iter().rev() {
        fs::write(directory.join(name), []).unwrap();
    }
    let mut capture = fixture
        .state
        .capture_member_bulk(call.clone())
        .unwrap()
        .unwrap();
    assert!(capture.describe().unwrap().total_bytes > 176 * 1024);
    fs::write(directory.join("additional.json"), []).unwrap();
    assert!(matches!(
        fixture.state.capture_member_bulk(call),
        Err("component.user_data_list_too_large")
    ));
    let listing: serde_json::Value = serde_json::from_slice(&collect(&mut capture)).unwrap();
    let actual = listing["entries"].as_array().unwrap();
    assert_eq!(actual.len(), MAX_LIST_ENTRIES);
    for (entry, expected) in actual.iter().zip(names) {
        assert_eq!(entry["name"], expected);
        assert_eq!(entry["kind"], "file");
        assert_eq!(entry["size_bytes"], 0);
    }
}

#[test]
fn devices_share_member_data_without_rebinding_the_original_transfer_actor() {
    let fixture = Fixture::new();
    let first = fixture.call("member.json", UserDataBulkIntent::Read);
    fixture
        .state
        .atomic_replace_member(first.scope(), first.relative_path(), b"shared member")
        .unwrap();
    let mut other_device = fixture.owner.clone();
    other_device.device_id = "other-device".into();
    other_device.client_session_id = "1".repeat(32);
    let second = call_for(&other_device, "member.json", UserDataBulkIntent::Read);
    assert_eq!(first.scope(), second.scope());
    assert_ne!(first.actor(), second.actor());
    let mut capture = fixture.state.capture_member_bulk(second).unwrap().unwrap();
    assert_eq!(collect(&mut capture), b"shared member");
    let mut other_member = fixture.owner.clone();
    other_member.member_id = Some("2".repeat(32));
    let other = call_for(&other_member, "member.json", UserDataBulkIntent::Read);
    assert!(fixture.state.capture_member_bulk(other).unwrap().is_none());
}

#[test]
fn maximum_and_empty_verified_replace_keep_original_owner_atomic_replace() {
    let fixture = Fixture::new();
    for bytes in [vec![255; MAX_FILE_BYTES], Vec::new()] {
        let call = fixture.call("nested/entry.json", UserDataBulkIntent::AtomicReplace);
        let (prepared, descriptor, receipt) = prepared(call.clone(), &bytes);
        let fingerprint = prepared.prepared_fingerprint().to_owned();
        let mut source = HeldSource::new(bytes.clone(), descriptor.sink.clone());
        let verified = prepared
            .verify_original_upload(&descriptor, &receipt, &fingerprint, &mut source)
            .unwrap();
        assert_eq!(
            source.reads,
            bytes.len().div_ceil(USER_DATA_COPY_BYTES as usize)
        );
        assert!(source.maximum_read <= USER_DATA_COPY_BYTES);
        assert_eq!(source.descriptions.get(), 2);
        assert!(
            fixture
                .state
                .atomic_replace_member_verified(verified)
                .unwrap()
                .applied
        );
        assert_eq!(
            fixture
                .state
                .read_member(call.scope(), call.relative_path())
                .unwrap()
                .bytes
                .unwrap(),
            bytes
        );
    }
}

#[test]
fn prepared_fingerprint_binds_path_component_member_operation_source_size_and_hash() {
    let fixture = Fixture::new();
    let call = fixture.call("entry.json", UserDataBulkIntent::AtomicReplace);
    let (original, _, _) = prepared(call.clone(), b"input");
    let expected = original.prepared_fingerprint().to_owned();
    let mut calls = Vec::new();
    let mut changed = call.clone();
    changed.relative_path = "other.json".into();
    calls.push(changed);
    let mut owner = fixture.owner.clone();
    owner.component_id = "yichen.other_component".into();
    calls.push(call_for(
        &owner,
        "entry.json",
        UserDataBulkIntent::AtomicReplace,
    ));
    owner = fixture.owner.clone();
    owner.member_id = Some("2".repeat(32));
    calls.push(call_for(
        &owner,
        "entry.json",
        UserDataBulkIntent::AtomicReplace,
    ));
    let mut changed = call.clone();
    changed.identity.idempotency_key = "3".repeat(32);
    calls.push(changed);
    for changed in calls {
        assert_ne!(
            prepared(changed, b"input").0.prepared_fingerprint(),
            expected
        );
    }
    let sha256 = format!("{:x}", Sha256::digest(b"input"));
    let snapshot = SourceSnapshot {
        object: TransferObjectRef { version: sha256.clone(), ..object("source-a") },
        total_bytes: 5,
    };
    let baseline = PreparedUserDataBulkReplace::new(
        call.clone(),
        snapshot.clone(),
        object("stage"),
        sha256.clone(),
    )
    .unwrap();
    let mut changed_source = snapshot.clone();
    changed_source.object.object_id = "source-b".into();
    let mut changed_size = snapshot.clone();
    changed_size.total_bytes = 4;
    let mut changed_hash = snapshot.clone();
    changed_hash.object.version = "4".repeat(64);
    for candidate in [
        PreparedUserDataBulkReplace::new(
            call.clone(),
            changed_source,
            object("stage"),
            sha256.clone(),
        )
        .unwrap(),
        PreparedUserDataBulkReplace::new(
            call.clone(),
            changed_size,
            object("stage"),
            sha256.clone(),
        )
        .unwrap(),
        PreparedUserDataBulkReplace::new(call, changed_hash, object("stage"), "4".repeat(64)).unwrap(),
    ] {
        assert_ne!(
            baseline.prepared_fingerprint(),
            candidate.prepared_fingerprint()
        );
    }
}

#[test]
fn unrelated_receipt_or_preparation_cannot_read_or_apply_the_staged_source() {
    let fixture = Fixture::new();
    let call = fixture.call("entry.json", UserDataBulkIntent::AtomicReplace);
    fixture
        .state
        .atomic_replace_member(call.scope(), call.relative_path(), b"original")
        .unwrap();
    for change in 0..7 {
        let (prepared, mut descriptor, mut receipt) = prepared(call.clone(), b"replacement");
        let mut fingerprint = prepared.prepared_fingerprint().to_owned();
        match change {
            0 => fingerprint = "0".repeat(64),
            1 => {
                receipt.actor = TransferActor::ServerMember {
                    member_id: "2".repeat(32),
                    device_id: fixture.owner.device_id.clone(),
                }
            }
            2 => receipt.storage_owner = "other-native-owner".into(),
            3 => receipt.identity.idempotency_key = "3".repeat(32),
            4 => descriptor.source.object_id = "other-source".into(),
            5 => receipt.sha256 = "4".repeat(64),
            6 => descriptor.total_bytes += 1,
            _ => unreachable!(),
        }
        let mut source = HeldSource::new(b"replacement".to_vec(), descriptor.sink.clone());
        assert!(matches!(
            prepared.verify_original_upload(&descriptor, &receipt, &fingerprint, &mut source),
            Err("component.user_data_bulk_binding_invalid")
        ));
        assert_eq!(source.reads, 0);
    }
    assert_eq!(
        fixture
            .state
            .read_member(call.scope(), call.relative_path())
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"original".as_slice())
    );
}

#[test]
fn altered_or_changed_final_bytes_are_rejected_before_any_owner_mutation() {
    let fixture = Fixture::new();
    let call = fixture.call("entry.json", UserDataBulkIntent::AtomicReplace);
    fixture
        .state
        .atomic_replace_member(call.scope(), call.relative_path(), b"original")
        .unwrap();
    for changed_version in [false, true] {
        let (prepared, descriptor, receipt) = prepared(call.clone(), b"replacement");
        let fingerprint = prepared.prepared_fingerprint().to_owned();
        let body = if changed_version {
            b"replacement".to_vec()
        } else {
            b"corrupted!!".to_vec()
        };
        let mut source = HeldSource::new(body, descriptor.sink.clone());
        source.changed_after_read = changed_version;
        assert!(
            prepared
                .verify_original_upload(&descriptor, &receipt, &fingerprint, &mut source)
                .is_err()
        );
    }
    assert_eq!(
        fixture
            .state
            .read_member(call.scope(), call.relative_path())
            .unwrap()
            .bytes
            .as_deref(),
        Some(b"original".as_slice())
    );
    let oversized = SourceSnapshot {
        object: object("source"),
        total_bytes: MAX_FILE_BYTES as u64 + 1,
    };
    assert!(matches!(
        PreparedUserDataBulkReplace::new(call, oversized, object("stage"), "4".repeat(64)),
        Err("component.user_data_file_too_large")
    ));
}
