use super::*;
use super::super::{journal::{RecordStorage, RecordError}, recovery::{Entity, Selection}};
use sha2::{Digest, Sha256};
use yichen_contracts::{TransferObjectRef, TransferReceiverIntent};

#[derive(Default)]
struct MemoryRecord(Vec<u8>);
impl RecordStorage for MemoryRecord {
    fn length(&self) -> Result<u64, RecordError> { Ok(self.0.len() as u64) }
    fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        self.0.get(offset as usize..offset as usize + length as usize).map(<[u8]>::to_vec).ok_or(RecordError::Unavailable)
    }
    fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        if offset != self.0.len() as u64 { return Err(RecordError::Unavailable); }
        self.0.extend_from_slice(bytes); Ok(())
    }
}

pub(super) fn prepared() -> Preparation {
    let actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() };
    let id = format!("{:x}", Sha256::digest(serde_json::to_vec(&("yichen.remote-client.receiver-locator.v1",
        "source", &actor, "native-owner", "original-operation")).unwrap()));
    let object = |id: &str| TransferObjectRef { domain: "system.local_file_manager".into(),
        object_id: id.into(), version: "v1".into(), binding_generation: 1 };
    #[cfg(windows)]
    let parent_path_native = "C:\\owned-fixture".encode_utf16().collect();
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let parent_path_native = b"/owned-fixture".to_vec();
    #[cfg(windows)]
    let entity = |id: u8| Entity { volume: 1, id: [id; 16], birth: 1 };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let entity = |id: u8| Entity::fixture(1, u64::from(id));
    Preparation { record_id: id, operation_id: "original-operation".into(), source_id: "source".into(), actor,
        receiver: TransferReceiverIntent { preparation_id: "original-stage".into(), device_id: "device".into(),
            storage_owner: "native-owner".into(), destination: object("stage-object") },
        source: Some(object("source-object")), published_source: None, total_bytes: Some(8), expected_sha256: None,
        purpose: DestinationPurpose::UserSelected,
        selection: Selection { parent_path_native, parent: entity(1), file_name: "download.bin".into(),
            private_directory_name: "yichen-receive-original-stage".into(), private_directory: entity(2),
            staging_name: "content.bin".into(), staging: entity(3) } }
}

#[test]
fn sparse_receiver_maintenance_uses_original_slots_and_does_not_repeat_a_running_page() {
    let mut schedule = ReceiverMaintenance::default();
    assert_eq!(schedule.select(1, false), None);
    assert_eq!(schedule.select(1, true), Some(0));
    assert_eq!(schedule.select(u64::MAX, true), None);
    schedule.complete(2, Some(ReceiverPageReport { next_skip: Some(8), ..Default::default() }));
    assert_eq!(schedule.select(60_001, true), None);
    assert_eq!(schedule.select(60_002, true), Some(8));
    schedule.complete(60_003, None);
    assert_eq!(schedule.select(120_003, true), Some(0));
}

#[cfg(windows)]
#[test]
fn trusted_maintenance_root_is_passive_and_uses_the_original_eager_resolver_only_on_the_page() {
    assert!(ReceiverMaintenanceConfig::from_trusted_program_root(std::path::Path::new("relative-root")).is_err());
    let unavailable = std::env::temp_dir().join(format!("yichen-missing-receiver-runtime-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()));
    let config = ReceiverMaintenanceConfig::from_trusted_program_root(&unavailable).unwrap();
    assert_eq!(config.trusted_program_root, unavailable);
    assert!(matches!(config.resolve(), Err(NativeError::Unavailable)));
    assert!(!unavailable.exists(), "passive construction and failed resolution do not create runtime assets");
}

#[test]
fn passive_cleanup_recovery_checks_full_original_locator_and_current_native_owner() {
    let original = prepared();
    let bytes = ReceiverRecord::create(MemoryRecord::default(), original.clone()).unwrap().into_storage().0;
    assert!(ReceiverRecord::recover_for_native_owner(MemoryRecord(bytes.clone()), &original.record_id, "native-owner", "device").is_ok());
    for (owner, device) in [("another-owner", "device"), ("native-owner", "another-device")] {
        assert!(matches!(ReceiverRecord::recover_for_native_owner(MemoryRecord(bytes.clone()), &original.record_id, owner, device), Err(RecordError::Quarantined)));
    }
    let mut substituted = original.clone(); substituted.source_id = "other-source".into();
    let bytes = ReceiverRecord::create(MemoryRecord::default(), substituted).unwrap().into_storage().0;
    assert!(matches!(ReceiverRecord::recover_for_native_owner(MemoryRecord(bytes), &original.record_id, "native-owner", "device"), Err(RecordError::Quarantined)));
}

#[test]
fn driver_return_observation_accepts_only_the_original_real_published_binding_resolution() {
    let mut original = prepared(); original.source = None;
    original.published_source = Some(super::super::receiver_expectation::PublishedSourceExpectation::File {
        entry_ref: "b".repeat(64), expected_revision: "v1".into(), total_bytes: 8 });
    original.validate().unwrap();
    let mut bound = original.clone();
    bound.source = Some(TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "b".repeat(64),
        version: "v1".into(), binding_generation: 17 });
    assert!(returned_preparation_matches(&original, &bound));
    bound.source.as_mut().unwrap().version = "another-version".into();
    assert!(!returned_preparation_matches(&original, &bound));
    bound.source.as_mut().unwrap().version = "v1".into();
    bound.receiver.storage_owner = "another-native-owner".into();
    assert!(!returned_preparation_matches(&original, &bound));
}

#[test]
fn reconnect_observations_are_bound_and_overflow_withholds_cleanup_instead_of_evicting_evidence() {
    let facts = ReconnectFacts::default();
    let key = ("native-owner".into(), "device".into(), "source".into(), "member".into());
    facts.note(ReceiverReconnect { key: key.clone(), observed_at: 2 });
    facts.note(ReceiverReconnect { key: key.clone(), observed_at: 1 });
    assert_eq!(facts.latest(&key).unwrap(), Some(2));
    let other = ("native-owner".into(), "other-device".into(), "source".into(), "member".into());
    assert_eq!(facts.latest(&other).unwrap(), None);
    for index in 0..SOURCE_OBSERVATIONS {
        facts.note(ReceiverReconnect { key: ("native-owner".into(), "device".into(), format!("source-{index}"), "member".into()), observed_at: 3 });
    }
    assert_eq!(facts.latest(&key), Err(CoreError::EffectUncertain));
}

#[test]
fn workspace_first_loss_is_not_reset_by_repeated_failure_and_real_success_clears_it() {
    let facts = ReconnectFacts::default();
    let key = ("native-owner".into(), "device".into(), "source".into(), "member".into());
    facts.note_workspace_interruption(ReceiverWorkspaceInterruption { key: key.clone(), observed_at: 10 });
    let first = facts.inner.lock().unwrap().sources[&key].first_loss.unwrap();
    facts.note_workspace_interruption(ReceiverWorkspaceInterruption { key: key.clone(), observed_at: 20 });
    let retained = facts.inner.lock().unwrap().sources[&key].first_loss.unwrap();
    assert_eq!(retained.observed_at, 10);
    assert_eq!(retained.started_at, first.started_at);
    for replacement in [
        ("other-owner".into(), "device".into(), "source".into(), "member".into()),
        ("native-owner".into(), "other-device".into(), "source".into(), "member".into()),
        ("native-owner".into(), "device".into(), "other-source".into(), "member".into()),
        ("native-owner".into(), "device".into(), "source".into(), "other-member".into()),
    ] {
        facts.note(ReceiverReconnect { key: replacement, observed_at: 30 });
        assert_eq!(facts.inner.lock().unwrap().sources[&key].first_loss.unwrap().observed_at, 10);
    }
    facts.note(ReceiverReconnect { key: key.clone(), observed_at: 30 });
    assert!(facts.inner.lock().unwrap().sources[&key].first_loss.is_none());
    facts.note_workspace_interruption(ReceiverWorkspaceInterruption { key: key.clone(), observed_at: 20 });
    assert!(facts.inner.lock().unwrap().sources[&key].first_loss.is_none(), "late old-connection loss cannot undo a newer successful source");
    facts.note_workspace_interruption(ReceiverWorkspaceInterruption { key: key.clone(), observed_at: 40 });
    assert_eq!(facts.inner.lock().unwrap().sources[&key].first_loss.unwrap().observed_at, 40);
}

#[test]
fn wall_clock_front_jump_cannot_skip_the_continuous_current_run_monotonic_window() {
    let facts = ReconnectState::default();
    let retention = Duration::from_millis(yichen_transfer::core::DISCONNECTION_RETENTION_MS);
    let start = facts.started_at;
    let first_loss = ReceiverLoss { observed_at: 10, started_at: start + Duration::from_secs(1) };
    assert!(!monotonic_retirement_due(&facts, Some(first_loss), start + retention));
    assert!(monotonic_retirement_due(&facts, Some(first_loss), start + retention + Duration::from_secs(1)));
    assert!(!monotonic_retirement_due(&facts, None, start + retention - Duration::from_millis(1)));
    assert!(monotonic_retirement_due(&facts, None, start + retention));
}

#[test]
fn only_a_real_workspace_connect_failure_starts_the_passive_loss_observation() {
    for kind in [RemoteTransportErrorKind::ConnectFailed, RemoteTransportErrorKind::ConnectTimedOut,
        RemoteTransportErrorKind::TlsHandshakeTimedOut] { assert!(connect_failure_is_workspace_loss(kind)); }
    for kind in [RemoteTransportErrorKind::InvalidTimeout, RemoteTransportErrorKind::NoCandidateAddresses,
        RemoteTransportErrorKind::InvalidCandidateAddress, RemoteTransportErrorKind::AddressResolutionFailed,
        RemoteTransportErrorKind::TooManyResolvedAddresses, RemoteTransportErrorKind::TlsConfigurationFailed,
        RemoteTransportErrorKind::TlsHandshakeFailed, RemoteTransportErrorKind::AlpnMismatch,
        RemoteTransportErrorKind::SocketConfigurationFailed, RemoteTransportErrorKind::OperationCancelled] {
        assert!(!connect_failure_is_workspace_loss(kind));
    }
}

#[test]
fn prior_process_clock_is_preserved_but_cleanup_waits_one_complete_running_window() {
    let state = super::super::maintenance::State { record_id: "a".repeat(64), paused: false,
        disconnected_since: Some(100), auto_resume_failed_session_sha256: None };
    let retention = yichen_transfer::core::DISCONNECTION_RETENTION_MS;
    assert!(!protected_retirement_due(&state, 200, 200 + retention - 1));
    assert!(protected_retirement_due(&state, 200, 200 + retention));
    assert_eq!(state.disconnected_since, Some(100));
    assert!(!protected_retirement_due(&state, 0, u64::MAX));
    assert!(!protected_retirement_due(&state, 200, 99));
}

#[test]
fn retirement_append_error_never_grants_delete_and_original_recovery_distinguishes_its_actual_tail() {
    struct FailedAppend { bytes: Vec<u8>, written: Option<usize> }
    impl RecordStorage for FailedAppend {
        fn length(&self) -> Result<u64, RecordError> { Ok(self.bytes.len() as u64) }
        fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
            self.bytes.get(offset as usize..offset as usize + length as usize)
                .map(<[u8]>::to_vec).ok_or(RecordError::Unavailable)
        }
        fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
            if offset != self.bytes.len() as u64 { return Err(RecordError::Quarantined); }
            self.bytes.extend_from_slice(&bytes[..self.written.unwrap_or(bytes.len()).min(bytes.len())]);
            Err(RecordError::Unavailable)
        }
    }
    let prepared = prepared();
    let prefix = ReceiverRecord::create(MemoryRecord::default(), prepared.clone()).unwrap().into_storage().0;
    for written in [Some(0), Some(17), None] {
        let mut record = ReceiverRecord::recover_for_native_owner(FailedAppend { bytes: prefix.clone(), written },
            &prepared.record_id, "native-owner", "device").unwrap();
        assert_eq!(record.append(Event::RetireIntent { disconnected_since: 10,
            decided_at: 10 + yichen_transfer::core::DISCONNECTION_RETENTION_MS }), Err(RecordError::Unavailable));
        assert!(!record.facts().retirement_dispatched, "unsuccessful append does not publish a durable retirement fact");
        assert_eq!(record.append(Event::RetireIntent { disconnected_since: 10,
            decided_at: 10 + yichen_transfer::core::DISCONNECTION_RETENTION_MS }), Err(RecordError::Quarantined),
            "the same unknown writer is poisoned and never retries");
        let actual = record.into_storage();
        let restored = ReceiverRecord::recover_for_native_owner(MemoryRecord(actual.bytes),
            &prepared.record_id, "native-owner", "device");
        match written {
            Some(0) => {
                let restored = restored.unwrap();
                assert!(!restored.facts().retirement_dispatched);
                assert!(restored.facts().retirement_allowed(),
                    "proved complete old prefix and no physical deletion is an unsuccessful expiry attempt, not a tombstone");
            }
            Some(_) => assert!(matches!(restored, Err(RecordError::Quarantined)),
                "partial intent is not truncated into a replayable safe prefix"),
            None => {
                let restored = restored.unwrap();
                assert!(restored.facts().retirement_dispatched && !restored.facts().retired);
                assert!(!restored.facts().retirement_allowed(), "full durable intent remains fenced even when its ACK was lost");
            }
        }
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{path::{Path, PathBuf}, sync::Arc};
    use yichen_contracts::{AuthenticatedTransferContext, TransferChecksumAlgorithm, TransferDirection,
        TransferEnqueueRequest, TransferReceivedStreamClaims, TransferReceiverCommitAcceptance,
        TransferResourceRequest, UnifiedTransferDescriptor, UnifiedTransferIdentity};
    use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, TransferSink};
    use super::super::super::{maintenance::State, native_tests::WorkerStop,
        preparation::{ReceiverRequest, prepare}, record::ResumeOwner, sink::HeldReceiver};

    const SINCE: u64 = 1000;
    const DUE: u64 = SINCE + yichen_transfer::core::DISCONNECTION_RETENTION_MS;
    const OWNER: &str = "fixture-native-owner";
    const DEVICE: &str = "fixture-device";

    struct Guard { descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext }
    impl AuthorizationGuard for Guard {
        fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
            _: AuthorizationPoint) -> Result<(), CoreError> {
            if *context == self.context && *descriptor == self.descriptor { Ok(()) } else { Err(CoreError::Revoked) }
        }
    }

    fn receiver(native: &NativeFiles, output: &Path, operation: &str) -> (HeldReceiver, Preparation, UnifiedTransferDescriptor) {
        let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: DEVICE.into() };
        let source = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "b".repeat(64), version: "v1".into(), binding_generation: 1 };
        let mut prepared = prepare(native, ReceiverRequest { source_id: "fixture-source", actor: &actor,
            storage_owner: OWNER, operation_id: operation, source: Some(&source), published_source: None,
            total_bytes: Some(8), expected_sha256: None }, &output.join(format!("{operation}.bin"))).unwrap();
        let original = prepared.preparation().clone();
        prepared.enqueue_intent(TransferEnqueueRequest { operation_id: operation.into(), chunk_bytes: 4,
            resource: TransferResourceRequest::FileDownload { entry_ref: source.object_id.clone(), expected_revision: source.version.clone(), receiver: original.receiver.clone() } }).unwrap();
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "fixture-source".into(), transfer_id: operation.into(), idempotency_key: operation.into() },
            direction: TransferDirection::Download, source, sink: original.receiver.destination.clone(), total_bytes: 8,
            chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        let context = AuthenticatedTransferContext { source_id: "fixture-source".into(), actor, session_binding: "fixture-session".into(), connection_epoch: 1 };
        let guard = Arc::new(Guard { descriptor: descriptor.clone(), context: context.clone() });
        let mut sink = prepared.bind(descriptor.clone(), context, guard).unwrap();
        sink.write_chunk(&descriptor, &original.receiver.preparation_id, 0, b"abcd").unwrap();
        (sink, original, descriptor)
    }

    fn stage_path(output: &Path, prepared: &Preparation) -> PathBuf {
        output.join(&prepared.selection.private_directory_name).join(&prepared.selection.staging_name)
    }

    fn disconnect(native: &NativeFiles, prepared: &Preparation, paused: bool) {
        let mut state = StateFile::recover(native.reopen_state(&prepared.record_id).unwrap(), &prepared.record_id).unwrap();
        state.store(State { record_id: prepared.record_id.clone(), paused, disconnected_since: Some(SINCE),
            auto_resume_failed_session_sha256: None }).unwrap();
    }

    fn scan(native: &NativeFiles, at: u64, running_since: u64, reconnected: Option<&str>) -> ReceiverPageReport {
        let mut summary = ReceiverPageReport::default();
        let mut skip = 0;
        loop {
            let report = maintain_page(native, OWNER, DEVICE, skip, running_since, || Ok(at),
                |prepared, _, _, claim| {
                    if reconnected == Some(prepared.operation_id.as_str()) { return Ok(ReceiverConnection::Reconnected); }
                    if let Some(claim) = claim { claim()?; }
                    Ok(ReceiverConnection::NoReconnect)
                }).unwrap();
            summary.examined += report.examined; summary.retired += report.retired;
            summary.deferred += report.deferred; summary.unavailable += report.unavailable;
            match report.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
        }
        summary
    }

    /// Real production native scan/record/state/exclusion/owned-handle delete.
    /// Reconnect and Host facts are synthetic; no network or canonical gate is claimed.
    #[test]
    #[ignore = "requires the prepared production worker and the serialized native slot"]
    fn owned_receiver_real_page_retirement_preserves_reconnect_replacement_unknown_and_completed_files() {
        let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit prepared production worker"));
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let root = workspace.join(".validation").join(format!("thin-receiver-retirement-{}", yichen_interconnect::client::random_hex::<16>().unwrap()));
        std::fs::create_dir_all(root.join("output")).unwrap();
        let root = root.canonicalize().unwrap(); assert!(root.starts_with(workspace.join(".validation")));
        let output = root.join("output");
        std::fs::write(output.join("already-completed-user-file.bin"), b"user-file-keep").unwrap();
        let (stop, native) = WorkerStop::start(&root, &executable, "receiver_retirement_real_page");

        let (sink, expired, _) = receiver(&native, &output, "expire"); drop(sink);
        observe_original_return(&native, &expired, ReceiverReturnObservation::Interrupted(
            BinaryRangeTransportEvent::observe_at(std::time::UNIX_EPOCH + std::time::Duration::from_millis(SINCE)).unwrap())).unwrap();
        let (sink, missing_clock, _) = receiver(&native, &output, "missing-clock"); drop(sink);
        let mut skip = 0;
        loop {
            let report = maintain_page(&native, OWNER, DEVICE, skip, SINCE, || Ok(SINCE), |prepared, _, _, _|
                Ok(if prepared.operation_id == missing_clock.operation_id { ReceiverConnection::LossObserved(SINCE) }
                    else { ReceiverConnection::NoReconnect })).unwrap();
            match report.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
        }
        let clock = StateFile::recover(native.reopen_state(&missing_clock.record_id).unwrap(), &missing_clock.record_id).unwrap();
        assert_eq!(clock.state().disconnected_since, Some(SINCE)); drop(clock);
        let (sink, active, _) = receiver(&native, &output, "active"); drop(sink); disconnect(&native, &active, false);
        let active_lease = native.admit_operation(&active.record_id).unwrap();
        let (sink, resumed, _) = receiver(&native, &output, "reconnected"); drop(sink); disconnect(&native, &resumed, false);
        let (sink, last_check_success, _) = receiver(&native, &output, "last-check-success"); drop(sink); disconnect(&native, &last_check_success, false);
        let last_check_lease = native.admit_operation(&last_check_success.record_id).unwrap();
        let (sink, claim_first, _) = receiver(&native, &output, "claim-first"); drop(sink); disconnect(&native, &claim_first, false);
        let claim_first_lease = native.admit_operation(&claim_first.record_id).unwrap();
        let (sink, paused, _) = receiver(&native, &output, "paused"); drop(sink); disconnect(&native, &paused, true);
        let (sink, replaced, _) = receiver(&native, &output, "replacement"); drop(sink); disconnect(&native, &replaced, false);
        let replacement_path = stage_path(&output, &replaced);
        std::fs::rename(&replacement_path, replacement_path.with_extension("original")).unwrap();
        std::fs::write(&replacement_path, b"keep").unwrap();

        let (mut sink, reserved, descriptor) = receiver(&native, &output, "commit-reserved");
        sink.write_chunk(&descriptor, &reserved.receiver.preparation_id, 4, b"efgh").unwrap();
        sink.reserve_commit(&descriptor, &yichen_transfer::integrity::sha256(b"abcdefgh")).unwrap();
        drop(sink); disconnect(&native, &reserved, false);
        let (mut sink, completed, descriptor) = receiver(&native, &output, "completed-download");
        sink.write_chunk(&descriptor, &completed.receiver.preparation_id, 4, b"efgh").unwrap();
        let sha256 = yichen_transfer::integrity::sha256(b"abcdefgh");
        sink.reserve_commit(&descriptor, &sha256).unwrap();
        let context = sink.context.clone(); let guard = sink.guard.clone();
        sink.record_acceptance(TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims {
            protocol_version: 1, descriptor: descriptor.clone(), context: context.clone(), ticket_id: "fixture-ticket".into(),
            receiver: completed.receiver.clone(), sha256: sha256.clone() }, accepted_revision: 2, accepted_at_unix_ms: SINCE }).unwrap();
        let receipt = sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &completed.receiver.preparation_id,
            sha256: &sha256 }, &context, guard.as_ref()).unwrap();
        assert_eq!(receipt.sha256, sha256);
        drop(sink); disconnect(&native, &completed, false);
        let (sink, unknown, _) = receiver(&native, &output, "unknown-retirement"); drop(sink); disconnect(&native, &unknown, false);
        let mut record = ReceiverRecord::recover(native.reopen_record(&unknown.record_id).unwrap(), ResumeOwner {
            record_id: &unknown.record_id, source_id: &unknown.source_id, actor: &unknown.actor, storage_owner: OWNER }).unwrap();
        record.append(Event::RetireIntent { disconnected_since: SINCE, decided_at: DUE }).unwrap(); drop(record);

        assert_eq!(scan(&native, DUE - 1, SINCE, None).retired, 0);
        assert!(stage_path(&output, &expired).exists());
        // A new process keeps first loss intact and waits for its own full
        // protection window, rather than trusting an unknown prior crash gap.
        assert_eq!(scan(&native, DUE, SINCE + 1, None).retired, 0);
        let old = StateFile::recover(native.reopen_state(&expired.record_id).unwrap(), &expired.record_id).unwrap();
        assert_eq!(old.state().disconnected_since, Some(SINCE)); drop(old);
        let mut calls = 0;
        assert!(!retire_original(&native, OWNER, DEVICE, &expired.record_id, SINCE + 1,
            &mut || { calls += 1; Ok(if calls == 1 { DUE + 1 } else { DUE }) },
            &mut |_, _, _, claim| {
                if let Some(claim) = claim { claim()?; }
                Ok(ReceiverConnection::NoReconnect)
            }).unwrap(), "backward clock before exact dispatch cannot bypass the protected window");
        assert!(stage_path(&output, &expired).exists());
        drop(last_check_lease);
        let mut final_checked = false;
        assert!(!retire_original(&native, OWNER, DEVICE, &last_check_success.record_id, SINCE + 1,
            &mut || Ok(DUE + 1), &mut |_, _, _, claim| {
                if claim.is_some() { final_checked = true; Ok(ReceiverConnection::Reconnected) }
                else { Ok(ReceiverConnection::NoReconnect) }
            }).unwrap(), "a real success published before final claim wins, even after the first observation");
        assert!(final_checked && stage_path(&output, &last_check_success).exists());
        let cleared = StateFile::recover(native.reopen_state(&last_check_success.record_id).unwrap(), &last_check_success.record_id).unwrap();
        assert_eq!(cleared.state().disconnected_since, None); drop(cleared);
        drop(claim_first_lease);
        let mut success_after_claim = false;
        assert!(retire_original(&native, OWNER, DEVICE, &claim_first.record_id, SINCE + 1,
            &mut || Ok(DUE + 1), &mut |_, _, _, claim| {
                if let Some(claim) = claim {
                    claim()?;
                    success_after_claim = true;
                }
                Ok(ReceiverConnection::NoReconnect)
            }).unwrap(), "after the grant and successful durable intent a new connection does not revive this original");
        assert!(success_after_claim && !stage_path(&output, &claim_first).exists());
        let report = scan(&native, DUE + 1, SINCE + 1, Some("reconnected"));
        assert_eq!(report.retired, 2); assert!(report.unavailable >= 1);
        assert!(!stage_path(&output, &expired).exists());
        assert!(!stage_path(&output, &missing_clock).exists());
        for prepared in [&active, &resumed, &paused, &reserved, &unknown] { assert!(stage_path(&output, prepared).exists()); }
        assert_eq!(std::fs::read(&replacement_path).unwrap(), b"keep");
        assert_eq!(std::fs::read(output.join("already-completed-user-file.bin")).unwrap(), b"user-file-keep");
        assert_eq!(std::fs::read(output.join(&completed.selection.file_name)).unwrap(), b"abcdefgh", "completed original downloads are user files, not stalled cache");
        let state = StateFile::recover(native.reopen_state(&resumed.record_id).unwrap(), &resumed.record_id).unwrap();
        assert_eq!(state.state().disconnected_since, None); drop(state);
        let retired = ReceiverRecord::recover_for_native_owner(native.reopen_record(&expired.record_id).unwrap(), &expired.record_id, OWNER, DEVICE).unwrap();
        assert!(retired.facts().retired); drop(retired);
        drop(active_lease);
        assert_eq!(scan(&native, DUE + 1, SINCE + 1, None).retired, 1, "after the actual original lease leaves, the next eligible receiver proceeds");
        assert!(!stage_path(&output, &active).exists());
        assert_eq!(std::fs::read(stage_path(&output, &unknown)).unwrap(), b"abcd", "unknown deletion is never replayed");
        let (sink, bad_candidate, _) = receiver(&native, &output, "bad-body-candidate"); drop(sink);
        let (sink, later_candidate, _) = receiver(&native, &output, "later-healthy-candidate"); drop(sink);
        let session_sha256 = super::super::super::receiver_resume::session_fingerprint("actual-fixture-session");
        observe_original_return(&native, &bad_candidate, ReceiverReturnObservation::AutomaticResumeFailed {
            session_sha256: session_sha256.clone() }).unwrap();
        let mut selected = std::collections::BTreeSet::new();
        let mut skip = 0;
        loop {
            let report = maintain_page(&native, OWNER, DEVICE, skip, SINCE + 1, || Ok(DUE + 1), |_, _, _, _|
                Ok(ReceiverConnection::Reconnected)).unwrap();
            if let Some(candidate) = report.resume {
                assert!(selected.insert(candidate.operation_id().to_owned()), "one refused metadata/body candidate cannot own every later page turn");
            }
            match report.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
        }
        assert!(selected.contains(&bad_candidate.operation_id) && selected.contains(&later_candidate.operation_id));
        let side = StateFile::recover(native.reopen_state(&bad_candidate.record_id).unwrap(), &bad_candidate.record_id).unwrap();
        assert_eq!(side.state().auto_resume_failed_session_sha256.as_deref(), Some(session_sha256.as_str()),
            "same-session keepalive clears loss, not the original failed-body suppression");
        drop(side);
        drop(native); stop.finish();
        eprintln!("owned receiver retirement fixture retained at {} report={report:?}", root.display());
    }
}
