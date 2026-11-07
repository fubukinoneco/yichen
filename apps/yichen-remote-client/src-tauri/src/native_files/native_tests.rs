use std::{path::PathBuf, sync::{Arc, Mutex}, time::{Duration, Instant}};

use yichen_contracts::{AuthenticatedTransferContext, TransferActor, TransferChecksumAlgorithm, TransferDirection,
    TransferReceivedStreamClaims, TransferReceiverCommitAcceptance, TransferResumeState, UnifiedTransferDescriptor,
    UnifiedTransferIdentity, UnifiedTransferState};
use yichen_file_worker::{FileWorkerConfig, NativeWorkerLifecycle};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    CoreLimits, TransferSession, TransferSink, TransferSource};

use super::{preparation::{ReceiverRequest, prepare}, source::HeldSource, windows::NativeFiles};

#[derive(Clone)]
struct FixtureGuard { descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext }
impl AuthorizationGuard for FixtureGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if context == &self.context && descriptor == &self.descriptor { Ok(()) } else { Err(CoreError::Revoked) }
    }
}

pub(super) struct WorkerStop {
    lifecycle: Arc<Mutex<Option<NativeWorkerLifecycle>>>,
    phase: &'static str,
    started: Instant,
}
impl WorkerStop {
    pub(super) fn start(root: &std::path::Path, executable: &std::path::Path, phase: &'static str) -> (Self, NativeFiles) {
        let owner = Self { lifecycle: Arc::new(Mutex::new(None)), phase, started: Instant::now() };
        let observed = owner.lifecycle.clone();
        let native = NativeFiles::launch(root, FileWorkerConfig::production(executable.to_owned()), move |lifecycle| {
            *observed.lock().unwrap() = Some(lifecycle); Ok(())
        }).expect("normal production worker startup");
        eprintln!("thin native phase={phase} startup_and_bootstrap_ms={} snapshot={:?}",
            owner.started.elapsed().as_millis(), native.lifecycle().snapshot());
        (owner, native)
    }
    pub(super) fn finish(&self) {
        let lifecycle = self.lifecycle.lock().unwrap().as_ref().unwrap().clone();
        let stopped = Instant::now();
        let deadline = stopped + Duration::from_secs(10);
        lifecycle.request_stop();
        let exited = lifecycle.wait_stopped_until(deadline);
        let mut snapshot = lifecycle.snapshot();
        while exited && (snapshot.host_io_threads != 0 || snapshot.host_supervisor_threads != 0)
            && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            snapshot = lifecycle.snapshot();
        }
        eprintln!("thin native phase={} total_ms={} stop_ms={} actual_exit={} snapshot={snapshot:?}",
            self.phase, self.started.elapsed().as_millis(), stopped.elapsed().as_millis(), exited);
        assert!(exited, "actual worker exit, not merely returned RPC");
        assert_eq!(snapshot.host_io_threads, 0);
        assert_eq!(snapshot.host_supervisor_threads, 0);
        self.lifecycle.lock().unwrap().take();
    }
}
impl Drop for WorkerStop {
    fn drop(&mut self) {
        if let Some(lifecycle) = self.lifecycle.lock().unwrap_or_else(|error| error.into_inner()).as_ref() {
            lifecycle.request_stop();
            let exited = lifecycle.wait_stopped_until(Instant::now() + Duration::from_secs(10));
            eprintln!("thin native failure-tail phase={} actual_exit={exited} snapshot={:?}",
                self.phase, lifecycle.snapshot());
        }
    }
}

/// Real normal-6 owned entities with a synthetic current-scope fence only.
/// The authenticated Missing/Ready Host consumer is a separate joint gate.
#[test]
#[ignore = "requires the prepared production worker and the serialized native slot"]
fn owned_userdata_missing_cleans_only_empty_original_stage_and_never_recreates_it() {
    use super::{picker::HeldDestination, preparation::{prepare_held, resume_original},
        receiver_expectation::PublishedSourceExpectation};
    use yichen_contracts::{ComponentUserDataDownloadOperation, TransferEnqueueRequest, TransferResourceRequest};
    let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit normal-6 worker"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let root = workspace.join(".validation").join(format!("thin-native-userdata-missing-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    let (stop, native) = WorkerStop::start(&root, &executable, "owned_userdata_missing");
    let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() };
    let expected = PublishedSourceExpectation::UserData { component_id: "fixture.component".into(), instance_id: "instance".into(),
        client_session_id: "client-session".into(), relative_path: "absent.bin".into(), operation: ComponentUserDataDownloadOperation::Read,
        operation_id: "missing-original-operation".into() };
    let request = || ReceiverRequest { source_id: "fixture-source", actor: &actor, storage_owner: "fixture-native-owner",
        operation_id: "missing-original-operation", source: None, published_source: Some(&expected), total_bytes: None, expected_sha256: None };
    let destination = HeldDestination::private_userdata(&native, "fixture-native-owner", &"a".repeat(64),
        "fixture.component", "absent.bin", ComponentUserDataDownloadOperation::Read).unwrap();
    let mut prepared = prepare_held(&native, request(), destination).unwrap();
    let original = prepared.preparation().clone();
    let enqueue = TransferEnqueueRequest { operation_id: original.operation_id.clone(), chunk_bytes: 32_768,
        resource: TransferResourceRequest::ComponentUserDataDownload { component_id: "fixture.component".into(), instance_id: "instance".into(),
            client_session_id: "client-session".into(), relative_path: "absent.bin".into(), operation: ComponentUserDataDownloadOperation::Read,
            receiver: original.receiver.clone() } };
    prepared.enqueue_intent(enqueue.clone()).unwrap();
    let fingerprint = enqueue.fingerprint().unwrap();
    assert_eq!(prepared.observe_userdata_missing(&fingerprint, || Err(CoreError::Revoked)), Err(CoreError::Revoked));
    assert!(prepared.facts().userdata_missing.is_none());
    assert_eq!(prepared.observe_userdata_missing(&"f".repeat(64), || Ok(())), Err(CoreError::InvalidContract));
    assert!(prepared.facts().userdata_missing.is_none());
    prepared.observe_userdata_missing(&fingerprint, || Ok(())).unwrap();
    assert_eq!(prepared.facts().userdata_missing.as_ref(), Some(&fingerprint));
    assert!(prepared.facts().descriptor.is_none() && prepared.facts().receipt.is_none());
    drop(prepared);
    // Recovery uses the same recorded parent/private/file identity and only
    // tolerates a missing stage after the original Missing fact. No CREATE.
    let mut resumed = resume_original(&native, request()).unwrap();
    assert_eq!(resumed.preparation(), &original);
    assert_eq!(resumed.observe_userdata_missing(&fingerprint, || Err(CoreError::Revoked)), Err(CoreError::Revoked));
    resumed.observe_userdata_missing(&fingerprint, || Ok(())).unwrap();
    assert_eq!(resumed.facts().enqueue_request.as_ref(), Some(&enqueue));
    drop(resumed); drop(native); stop.finish(); drop(stop);
    eprintln!("owned Missing fixture retained at {}", root.display());
}

/// Synthetic Host source/authentication/acceptance; real native receive,
/// commit, same-cap verified reads and owned removal. The Unix no-birth case
/// is exercised by the platform owner, not by fabricating Windows entities.
#[test]
#[ignore = "requires the prepared production worker and the serialized native slot"]
fn owned_userdata_completed_reader_keeps_the_original_cap_and_never_removes_a_replacement() {
    use super::{completed::{CompletedBody, CompletedExpectation, CompletedUserDataExpectation},
        picker::HeldDestination, preparation::prepare_held, receiver_expectation::PublishedSourceExpectation,
        record::ResumeOwner};
    use yichen_contracts::{ComponentUserDataDownloadOperation, TransferEnqueueRequest, TransferManagementResponse,
        TransferObjectRef, TransferResourceRequest, TransferTaskCategory, TransferTaskStatus};
    use yichen_transfer::core::SourceSnapshot;

    struct FixtureSource { object: TransferObjectRef, bytes: Vec<u8> }
    impl TransferSource for FixtureSource {
        fn describe(&self) -> Result<SourceSnapshot, CoreError> {
            Ok(SourceSnapshot { object: self.object.clone(), total_bytes: self.bytes.len() as u64 })
        }
        fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
            if object != &self.object { return Err(CoreError::Conflict); }
            let end = offset.checked_add(u64::from(length)).ok_or(CoreError::LimitExceeded)?;
            Ok(self.bytes.get(offset as usize..end as usize).ok_or(CoreError::LimitExceeded)?.to_vec())
        }
    }
    let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit live-consume worker"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let root = workspace.join(".validation").join(format!("thin-native-userdata-reader-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    let (stop, native) = WorkerStop::start(&root, &executable, "owned_userdata_live_reader");
    let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() };
    for (size, revoked_after_conversion) in [(0usize, false), (32_771, false), (32_771, true)] {
        let operation_id = format!("userdata-live-reader-{size}-{revoked_after_conversion}");
        let result_id = yichen_transfer::integrity::sha256(operation_id.as_bytes());
        let bytes: Vec<_> = (0..size).map(|index| (index % 251) as u8).collect();
        let sha256 = yichen_transfer::integrity::sha256(&bytes);
        let source = FixtureSource { object: TransferObjectRef { domain: "component.user_data".into(),
            object_id: "actual-userdata-object".into(), version: sha256.clone(), binding_generation: 31 }, bytes: bytes.clone() };
        let expected = PublishedSourceExpectation::UserData { component_id: "fixture.component".into(), instance_id: "instance".into(),
            client_session_id: "client-session".into(), relative_path: "document.bin".into(), operation: ComponentUserDataDownloadOperation::Read,
            operation_id: operation_id.clone() };
        let destination = HeldDestination::private_userdata(&native, "fixture-native-owner", &result_id,
            "fixture.component", "document.bin", ComponentUserDataDownloadOperation::Read).unwrap();
        let mut prepared = prepare_held(&native, ReceiverRequest { source_id: "fixture-source", actor: &actor,
            storage_owner: "fixture-native-owner", operation_id: &operation_id, source: None, published_source: Some(&expected),
            total_bytes: None, expected_sha256: None }, destination).unwrap();
        let original = prepared.preparation().clone();
        prepared.enqueue_intent(TransferEnqueueRequest { operation_id: operation_id.clone(), chunk_bytes: 32_768,
            resource: TransferResourceRequest::ComponentUserDataDownload { component_id: "fixture.component".into(), instance_id: "instance".into(),
                client_session_id: "client-session".into(), relative_path: "document.bin".into(), operation: ComponentUserDataDownloadOperation::Read,
                receiver: original.receiver.clone() } }).unwrap();
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "fixture-source".into(), transfer_id: operation_id.clone(), idempotency_key: operation_id.clone() },
            direction: TransferDirection::Download, source: source.object.clone(), sink: original.receiver.destination.clone(),
            total_bytes: size as u64, chunk_bytes: 32_768, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(sha256.clone()) };
        let context = AuthenticatedTransferContext { source_id: "fixture-source".into(), actor: actor.clone(),
            session_binding: "fixture-session".into(), connection_epoch: 1 };
        let guard = Arc::new(FixtureGuard { descriptor: descriptor.clone(), context: context.clone() });
        let host_fingerprint = "c".repeat(64);
        let mut sink = prepared.bind_with_fingerprint(descriptor.clone(), context.clone(), Some(host_fingerprint.clone()), guard.clone()).unwrap();
        let mut session = TransferSession::restore(TransferResumeState { descriptor: descriptor.clone(), actor: actor.clone(),
            staging_id: original.receiver.preparation_id.clone(), state: UnifiedTransferState::Admitted, verified_chunks: vec![],
            verified_sha256: None, expires_at_unix_ms: 100_000 }, descriptor.clone(), context.clone(), 1,
            CoreLimits::default(), guard.as_ref(), &source, &mut sink).unwrap();
        for offset in (0..size).step_by(32_768) {
            let chunk = &bytes[offset..(offset + 32_768).min(size)];
            session.receive_chunk(&descriptor.source.version, offset as u64, chunk,
                &yichen_transfer::integrity::sha256(chunk), 1, guard.as_ref(), &mut sink).unwrap();
        }
        assert_eq!(sink.verify_received_and_reserve(&mut session, 1, &source).unwrap(), sha256);
        let acceptance = TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims { protocol_version: 1,
            descriptor: descriptor.clone(), context: context.clone(), ticket_id: "fixture-ticket".into(), receiver: original.receiver.clone(),
            sha256: sha256.clone() }, accepted_revision: 2, accepted_at_unix_ms: 1 };
        sink.record_acceptance(acceptance.clone()).unwrap();
        let receipt = sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &original.receiver.preparation_id,
            sha256: &sha256 }, &context, guard.as_ref()).unwrap();
        sink.record_host_confirmation(&TransferManagementResponse::Task { task: TransferTaskStatus {
            identity: descriptor.identity.clone(), category: TransferTaskCategory::File, direction: descriptor.direction,
            state: UnifiedTransferState::Completed, total_bytes: size as u64, verified_bytes: size as u64, sent_bytes: size as u64,
            accepted_sequence: 1, revision: 3, display_name: None, owner: None, can_cancel: false, error: None },
            acceptance: Some(acceptance), receipt: Some(receipt.clone()) }).unwrap();
        let fingerprint = original.selection.staging.fingerprint().unwrap();
        let reader = sink.into_live_userdata_reader().unwrap().expect("fresh completion keeps the same held cap");
        drop(session);
        let owner = || ResumeOwner { record_id: &original.record_id, source_id: "fixture-source", actor: &actor, storage_owner: "fixture-native-owner" };
        let completed = || CompletedExpectation { source: &descriptor.source, total_bytes: size as u64, sha256: &sha256 };
        let userdata = || CompletedUserDataExpectation { result_id: &result_id, component_id: "fixture.component", relative_path: "document.bin",
            operation: ComponentUserDataDownloadOperation::Read, host_prepared_fingerprint: &host_fingerprint };
        assert!(matches!(CompletedBody::open_userdata(&native, owner(), &receipt, &fingerprint, completed(), userdata()),
            Err(CoreError::Conflict)), "a parallel cold reopen cannot replace the retained original operation");
        let wrong_actor = TransferActor::ServerMember { member_id: "another-member".into(), device_id: "fixture-device".into() };
        assert_eq!(reader.read(ResumeOwner { actor: &wrong_actor, ..owner() }, &receipt, &fingerprint,
            completed(), userdata(), 0, 0), Err(CoreError::Conflict));
        let wrong_userdata = CompletedUserDataExpectation { relative_path: "another.bin", ..userdata() };
        assert_eq!(reader.read(owner(), &receipt, &fingerprint, completed(), wrong_userdata, 0, 0), Err(CoreError::Conflict));
        assert_eq!(reader.read(owner(), &receipt, &fingerprint, completed(), userdata(), 0, 32_769), Err(CoreError::LimitExceeded));
        let mut actual = Vec::new();
        for offset in (0..size).step_by(32_768) {
            actual.extend(reader.read(owner(), &receipt, &fingerprint, completed(), userdata(), offset as u64,
                (size - offset).min(32_768) as u32).unwrap());
        }
        assert_eq!(actual, bytes);
        assert_eq!(reader.read(owner(), &receipt, &fingerprint, completed(), userdata(), size as u64, 0).unwrap(), Vec::<u8>::new());
        if revoked_after_conversion {
            let calls = std::cell::Cell::new(0u32);
            assert_eq!(reader.release(owner(), &receipt, &fingerprint, completed(), userdata(),
                || native.userdata_parent("fixture-native-owner", false).map(|(_, private, _)| private)
                    .map_err(|_| CoreError::StorageUnavailable), || {
                    calls.set(calls.get() + 1);
                    if calls.get() == 1 { Ok(()) } else { Err(CoreError::Revoked) }
                }), Err(CoreError::EffectUncertain));
            assert_eq!(calls.get(), 2, "source revocation is observed after the one cap transfer, before delete");
            assert_eq!(reader.release(owner(), &receipt, &fingerprint, completed(), userdata(),
                || panic!("unknown must retain the same original operation, not consume another cap"), || Ok(())),
                Err(CoreError::EffectUncertain));
            assert_eq!(reader.read(owner(), &receipt, &fingerprint, completed(), userdata(), 0, 0), Err(CoreError::EffectUncertain));
            let (_, _, parent_path) = native.userdata_parent("fixture-native-owner", false).unwrap();
            assert_eq!(std::fs::metadata(parent_path.join(&original.selection.file_name)).unwrap().len(), size as u64,
                "conversion without current authority cannot delete the received bytes");
            continue;
        }
        reader.release(owner(), &receipt, &fingerprint, completed(), userdata(),
            || native.userdata_parent("fixture-native-owner", false).map(|(_, private, _)| private)
                .map_err(|_| CoreError::StorageUnavailable), || Ok(())).unwrap();
        assert_eq!(reader.read(owner(), &receipt, &fingerprint, completed(), userdata(), 0, 0), Err(CoreError::InvalidState));
        let (_, private, _) = native.userdata_parent("fixture-native-owner", false).unwrap();
        let mut replacement = private.create_staging(&original.selection.file_name).unwrap();
        replacement.write_range(0, b"replacement").unwrap();
        reader.release(owner(), &receipt, &fingerprint, completed(), userdata(),
            || panic!("known removal must not reopen the old name"), || Ok(())).unwrap();
        let snapshot = replacement.snapshot().unwrap();
        assert_eq!(replacement.read_range(snapshot, 0, 11).unwrap(), b"replacement");
        drop(replacement); drop(reader);
    }
    drop(native); stop.finish(); drop(stop);
    eprintln!("owned live userdata reader fixture retained at {}", root.display());
}

/// Synthetic authentication/acceptance only; real Windows source, normal-6
/// worker, staged bytes, restart, original entity and receipt. No Host or UI.
#[test]
#[ignore = "requires the explicitly prepared production worker and serialized native slot"]
fn owned_windows_receiver_restart_preserves_original_entity_and_receipt() {
    let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit normal-6 worker path"));
    assert!(executable.is_absolute());
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let root = workspace.join(".validation").join(format!("thin-native-receiver-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()));
    std::fs::create_dir_all(root.join("output")).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    let source_path = root.join("source.bin");
    let destination = root.join("output").join("download.bin");
    let bytes: Vec<u8> = (0..32_771usize).map(|index| (index % 251) as u8).collect();
    std::fs::write(&source_path, &bytes).unwrap();

    let (stop, native) = WorkerStop::start(&root, &executable, "source_and_staging");
    let mut source = HeldSource::open(&native, &source_path, &"a".repeat(64)).unwrap();
    let source_snapshot = source.describe().unwrap();
    assert_eq!(source.read_chunk(&source_snapshot.object, 0, bytes.len() as u32).unwrap(), bytes);
    let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() };
    let request = || ReceiverRequest { source_id: "fixture-source", actor: &actor, storage_owner: "fixture-native-owner",
        operation_id: "fixture-original-operation", source: Some(&source_snapshot.object), published_source: None, total_bytes: Some(bytes.len() as u64),
        expected_sha256: None };
    let mut prepared = prepare(&native, request(), &destination).unwrap();
    let original = prepared.preparation().clone();
    prepared.enqueue_intent(yichen_contracts::TransferEnqueueRequest { operation_id: original.operation_id.clone(),
        chunk_bytes: 1_048_576, resource: yichen_contracts::TransferResourceRequest::FileDownload {
            entry_ref: original.source.as_ref().unwrap().object_id.clone(), expected_revision: original.source.as_ref().unwrap().version.clone(),
            receiver: original.receiver.clone() } }).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: "fixture-source".into(), transfer_id: "fixture-original-task".into(), idempotency_key: "fixture-original-operation".into() },
        direction: TransferDirection::Download, source: source_snapshot.object.clone(), sink: original.receiver.destination.clone(),
        total_bytes: bytes.len() as u64, chunk_bytes: 1_048_576, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let context = AuthenticatedTransferContext { source_id: "fixture-source".into(), actor: actor.clone(),
        session_binding: "fixture-session".into(), connection_epoch: 1 };
    let guard = Arc::new(FixtureGuard { descriptor: descriptor.clone(), context: context.clone() });
    let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
    let mut session = TransferSession::restore(TransferResumeState { descriptor: descriptor.clone(), actor: actor.clone(),
        staging_id: original.receiver.preparation_id.clone(), state: UnifiedTransferState::Admitted, verified_chunks: vec![],
        verified_sha256: None, expires_at_unix_ms: 100_000 }, descriptor.clone(), context.clone(), 1,
        CoreLimits::default(), guard.as_ref(), &source, &mut sink).unwrap();
    let sha256 = yichen_transfer::integrity::sha256(&bytes);
    session.receive_chunk(&descriptor.source.version, 0, &bytes, &sha256, 1, guard.as_ref(), &mut sink).unwrap();
    assert_eq!(sink.verify_received_and_reserve(&mut session, 1, &source).unwrap(), sha256);
    assert_eq!(sink.full_body_passes(), 1);
    drop(session); drop(sink); drop(source); drop(native); stop.finish(); drop(stop);
    assert!(!destination.exists());

    let (stop, native) = WorkerStop::start(&root, &executable, "changed_destination_rejected");
    assert!(matches!(prepare(&native, request(), &root.join("output").join("changed.bin")), Err(CoreError::Conflict)));
    drop(native); stop.finish(); drop(stop);
    assert!(!root.join("output").join("changed.bin").exists());

    let (stop, native) = WorkerStop::start(&root, &executable, "original_native_effect");
    let prepared = prepare(&native, request(), &destination).unwrap();
    assert_eq!(prepared.preparation(), &original);
    let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
    assert_eq!(sink.record.facts().chunks.len(), 1);
    assert_eq!(sink.read_resume_chunk(&descriptor, &original.receiver.preparation_id, 0, bytes.len() as u32).unwrap(), bytes);
    let acceptance = TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims { protocol_version: 1,
        descriptor: descriptor.clone(), context: context.clone(), ticket_id: "fixture-ticket".into(), receiver: original.receiver.clone(),
        sha256: sha256.clone() }, accepted_revision: 2, accepted_at_unix_ms: 1 };
    sink.record_acceptance(acceptance).unwrap();
    // Crash interval: native effect completed, but its receipt was not written.
    sink.fault_rename_without_receipt().unwrap();
    drop(sink); drop(native); stop.finish(); drop(stop);

    let (stop, native) = WorkerStop::start(&root, &executable, "original_receipt_recovery");
    let prepared = prepare(&native, request(), &destination).unwrap();
    let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
    assert!(!sink.has_stage());
    let receipt = sink.lookup_receipt(&descriptor, &context).unwrap().expect("original physical entity receipt");
    assert_eq!(receipt.sha256, sha256);
    assert_eq!(receipt.storage_owner, "fixture-native-owner");
    assert_eq!(receipt.receipt_id, "fixture-original-operation");
    assert_eq!(sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &original.receiver.preparation_id,
        sha256: &sha256 }, &context, guard.as_ref()).unwrap(), receipt);
    drop(sink); drop(native); stop.finish(); drop(stop);
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    assert_eq!(std::fs::read(&source_path).unwrap(), bytes);
    eprintln!("owned native fixture retained at {}", root.display());
}
