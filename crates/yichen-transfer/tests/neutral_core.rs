use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use yichen_contracts::{
    AuthenticatedTransferContext, TransferActor, TransferCapabilities, TransferChecksumAlgorithm,
    TransferCommitReceipt, TransferCommitStatus, TransferDirection, TransferObjectRef,
    UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    UNIFIED_TRANSFER_PROTOCOL_VERSION,
};
use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, ChunkAcceptance, CommitRequest, CoreError, CoreLimits,
    SourceSnapshot, TransferSession, TransferSink, TransferSource,
};
use yichen_transfer::integrity::sha256;

#[derive(Default)]
struct Guard {
    denied: Cell<Option<AuthorizationPoint>>,
    calls: RefCell<Vec<AuthorizationPoint>>,
}
impl AuthorizationGuard for Guard {
    fn authorize(
        &self,
        _: &AuthenticatedTransferContext,
        _: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        self.calls.borrow_mut().push(point);
        if self.denied.get() == Some(point) {
            Err(CoreError::Revoked)
        } else {
            Ok(())
        }
    }
}

struct Source {
    snapshot: SourceSnapshot,
    bytes: Vec<u8>,
}
impl TransferSource for Source {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(self.snapshot.clone())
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
        Ok(self.bytes[offset as usize..offset as usize + length as usize].to_vec())
    }
}

#[derive(Default)]
struct Sink {
    chunks: BTreeMap<u64, Vec<u8>>,
    published: Option<Vec<u8>>,
    receipt: Option<TransferCommitReceipt>,
    writes: usize,
    reads: usize,
    commits: usize,
    lose_ack: bool,
    wrong_receipt: bool,
    wrong_owner: bool,
}
impl TransferSink for Sink {
    fn expected_storage_owner(
        &self,
        _: &UnifiedTransferDescriptor,
        _: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        Ok("trusted-storage-host".into())
    }
    fn write_chunk(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.writes += 1;
        self.chunks.insert(offset, bytes.to_vec());
        Ok(())
    }
    fn read_chunk(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &str,
        offset: u64,
        _: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.reads += 1;
        self.chunks
            .get(&offset)
            .cloned()
            .ok_or(CoreError::StorageUnavailable)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        self.commits += 1;
        let bytes: Vec<u8> = self.chunks.values().flatten().copied().collect();
        if bytes.len() as u64 != request.descriptor.total_bytes || sha256(&bytes) != request.sha256
        {
            return Err(CoreError::Integrity);
        }
        let mut object = request.descriptor.sink.clone();
        object.version = "committed-v2".into();
        let mut receipt = TransferCommitReceipt {
            identity: request.descriptor.identity.clone(),
            status: TransferCommitStatus::Committed,
            object,
            storage_owner: self.expected_storage_owner(request.descriptor, context)?,
            actor: context.actor.clone(),
            size_bytes: bytes.len() as u64,
            sha256: request.sha256.into(),
            receipt_id: "receipt-1".into(),
        };
        self.published = Some(bytes);
        self.receipt = Some(receipt.clone());
        if self.lose_ack {
            return Err(CoreError::EffectUncertain);
        }
        if self.wrong_receipt {
            receipt.identity.transfer_id = "unrelated".into();
        }
        if self.wrong_owner {
            receipt.storage_owner = "unrelated-host".into();
        }
        Ok(receipt)
    }
    fn lookup_receipt(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        Ok(self.receipt.clone())
    }
}

fn fixture(
    bytes: &[u8],
) -> (
    UnifiedTransferDescriptor,
    AuthenticatedTransferContext,
    Source,
    Sink,
    Guard,
) {
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
            source_id: "trusted-source".into(),
            transfer_id: "transfer-1".into(),
            idempotency_key: "request-1".into(),
        },
        direction: TransferDirection::Download,
        source: TransferObjectRef {
            domain: "pixel.asset".into(),
            object_id: "asset-1".into(),
            version: "source-v1".into(),
            binding_generation: 4,
        },
        sink: TransferObjectRef {
            domain: "client.file".into(),
            object_id: "picked-target".into(),
            version: "not-created".into(),
            binding_generation: 8,
        },
        total_bytes: bytes.len() as u64,
        chunk_bytes: 4,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha256(bytes)),
    };
    let context = AuthenticatedTransferContext {
        source_id: "trusted-source".into(),
        actor: TransferActor::ServerMember {
            member_id: "server-member".into(),
            device_id: "device-1".into(),
        },
        session_binding: "session-1".into(),
        connection_epoch: 1,
    };
    let source = Source {
        snapshot: SourceSnapshot {
            object: descriptor.source.clone(),
            total_bytes: descriptor.total_bytes,
        },
        bytes: bytes.to_vec(),
    };
    (
        descriptor,
        context,
        source,
        Sink::default(),
        Guard::default(),
    )
}

#[test]
fn old_sink_disclosure_qualification_fails_closed_without_reading_or_writing() {
    let (descriptor, context, _, sink, _) = fixture(b"abcd");
    assert_eq!(
        sink.qualify_resume(&descriptor, "stage", &context),
        Err(CoreError::SourceUnavailable)
    );
    assert_eq!((sink.reads, sink.writes, sink.commits), (0, 0, 0));
}

fn session(
    descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext,
    guard: &Guard,
) -> TransferSession {
    let mut session = TransferSession::enqueue(
        descriptor.clone(),
        context.clone(),
        "stage-1".into(),
        1000,
        1,
        CoreLimits::default(),
        guard,
    )
    .expect("enqueue");
    assert_eq!(session.state(), UnifiedTransferState::Queued);
    session.admit(2, guard).expect("admit");
    session
}

#[test]
fn received_verification_reads_staging_once_checks_sender_chunks_and_optional_whole_digest() {
    for (expected, corrupt, incomplete) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (false, false, true),
    ] {
        let bytes = b"sender bytes with tail";
        let (mut descriptor, context, source, mut sink, guard) = fixture(bytes);
        descriptor.direction = TransferDirection::Upload;
        descriptor.expected_sha256 = expected.then(|| sha256(b"a different source whole digest"));
        let mut transfer = session(&descriptor, &context, &guard);
        for (index, chunk) in bytes.chunks(descriptor.chunk_bytes as usize).enumerate() {
            if incomplete && index == 1 {
                continue;
            }
            transfer
                .receive_chunk(
                    &descriptor.source.version,
                    index as u64 * u64::from(descriptor.chunk_bytes),
                    chunk,
                    &sha256(chunk),
                    3,
                    &guard,
                    &mut sink,
                )
                .unwrap();
        }
        if corrupt {
            sink.chunks.get_mut(&0).unwrap()[0] ^= 1;
        }
        let result = transfer.verify_received(4, &guard, &source, &mut sink);
        if expected || corrupt || incomplete {
            assert_eq!(result, Err(CoreError::Integrity));
            assert!(transfer.receipt().is_none());
            assert!(sink.published.is_none());
        } else {
            assert_eq!(result.unwrap(), sha256(bytes));
            assert_eq!(
                sink.reads,
                bytes.len().div_ceil(descriptor.chunk_bytes as usize)
            );
            assert_eq!(transfer.state(), UnifiedTransferState::Verifying);
            assert_eq!(
                transfer
                    .commit(5, &guard, &source, &mut sink)
                    .unwrap()
                    .sha256,
                sha256(bytes)
            );
        }
    }
}

#[test]
fn sequential_tail_empty_and_non_file_source_require_domain_receipt() {
    for bytes in [b"".as_slice(), b"abc", b"abcdefghij"] {
        let (descriptor, context, mut source, mut sink, guard) = fixture(bytes);
        let mut session = session(&descriptor, &context, &guard);
        while session
            .transfer_next(3, &guard, &mut source, &mut sink)
            .expect("quantum")
        {}
        assert_eq!(session.completed_bytes(), bytes.len() as u64);
        assert!(session.receipt().is_none());
        assert!(sink.published.is_none());
        let digest = session
            .verify(&sha256(bytes), 4, &guard, &source, &mut sink)
            .expect("verify");
        assert_eq!(digest, sha256(bytes));
        assert_eq!(
            sink.reads, 0,
            "sequential stream does not reread all chunks"
        );
        assert_eq!(session.state(), UnifiedTransferState::Verifying);
        let receipt = session
            .commit(5, &guard, &source, &mut sink)
            .expect("commit");
        assert_eq!(receipt.storage_owner, "trusted-storage-host");
        assert_ne!(receipt.storage_owner, descriptor.sink.domain);
        assert_eq!(session.state(), UnifiedTransferState::Completed);
        assert_eq!(sink.published.as_deref(), Some(bytes));
        assert!(guard
            .calls
            .borrow()
            .contains(&AuthorizationPoint::ReadSource));
    }
}

#[test]
fn forged_storage_owner_is_rejected_on_commit_and_recovery() {
    for recovery in [false, true] {
        let bytes = b"owner binding";
        let (descriptor, context, mut source, mut sink, guard) = fixture(bytes);
        let mut transfer = session(&descriptor, &context, &guard);
        while transfer
            .transfer_next(3, &guard, &mut source, &mut sink)
            .expect("bytes")
        {}
        transfer
            .verify(&sha256(bytes), 4, &guard, &source, &mut sink)
            .expect("verify");
        if recovery {
            sink.lose_ack = true;
            assert_eq!(
                transfer.commit(5, &guard, &source, &mut sink),
                Err(CoreError::EffectUncertain)
            );
            sink.receipt
                .as_mut()
                .expect("actual persisted receipt")
                .storage_owner = "unrelated-host".into();
            assert_eq!(
                transfer.recover_receipt(6, &guard, &mut sink),
                Err(CoreError::ReceiptMismatch)
            );
        } else {
            sink.wrong_owner = true;
            assert_eq!(
                transfer.commit(5, &guard, &source, &mut sink),
                Err(CoreError::ReceiptMismatch)
            );
        }
        assert_eq!(transfer.state(), UnifiedTransferState::EffectUncertain);
        assert_eq!(sink.commits, 1, "recovery never replays the OS effect");
    }
}

#[test]
fn corrupt_short_overlap_out_of_range_and_mixed_version_never_publish() {
    let (descriptor, context, source, mut sink, guard) = fixture(b"abcdefghij");
    let mut session = session(&descriptor, &context, &guard);
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            0,
            b"abcd",
            &sha256(b"BAD!"),
            3,
            &guard,
            &mut sink
        ),
        Err(CoreError::Integrity)
    );
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            0,
            b"abc",
            &sha256(b"abc"),
            3,
            &guard,
            &mut sink
        ),
        Err(CoreError::Integrity)
    );
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            1,
            b"abcd",
            &sha256(b"abcd"),
            3,
            &guard,
            &mut sink
        ),
        Err(CoreError::InvalidContract)
    );
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            12,
            b"abcd",
            &sha256(b"abcd"),
            3,
            &guard,
            &mut sink
        ),
        Err(CoreError::InvalidContract)
    );
    assert_eq!(
        session.receive_chunk(
            "source-v2",
            0,
            b"abcd",
            &sha256(b"abcd"),
            3,
            &guard,
            &mut sink
        ),
        Err(CoreError::Conflict)
    );
    assert_eq!(sink.writes, 0);
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            0,
            b"abcd",
            &sha256(b"abcd"),
            3,
            &guard,
            &mut sink
        ),
        Ok(ChunkAcceptance::Stored)
    );
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            0,
            b"abcd",
            &sha256(b"abcd"),
            3,
            &guard,
            &mut sink
        ),
        Ok(ChunkAcceptance::Duplicate)
    );
    assert_eq!(
        session.receive_chunk(
            "source-v1",
            0,
            b"DIFF",
            &sha256(b"DIFF"),
            3,
            &guard,
            &mut sink
        ),
        Err(CoreError::Conflict)
    );
    assert_eq!(sink.writes, 1);
    assert_eq!(session.completed_bytes(), 4);
    assert_eq!(
        session.verify(&sha256(b"abcdefghij"), 4, &guard, &source, &mut sink),
        Err(CoreError::Integrity)
    );
    assert!(sink.published.is_none());
}

#[test]
fn out_of_order_reassembly_hashes_the_whole_byte_sequence_once() {
    let (descriptor, context, source, mut sink, guard) = fixture(b"abcdefghij");
    let mut session = session(&descriptor, &context, &guard);
    for (offset, bytes) in [(8, b"ij".as_slice()), (4, b"efgh"), (0, b"abcd")] {
        session
            .receive_chunk(
                "source-v1",
                offset,
                bytes,
                &sha256(bytes),
                3,
                &guard,
                &mut sink,
            )
            .expect("chunk");
    }
    session
        .verify(&sha256(b"abcdefghij"), 4, &guard, &source, &mut sink)
        .expect("verify");
    assert_eq!(sink.reads, 3);
    session
        .commit(5, &guard, &source, &mut sink)
        .expect("commit");
    assert_eq!(sink.published.as_deref(), Some(b"abcdefghij".as_slice()));
}

#[test]
fn persisted_ranges_restore_only_same_source_actor_device_and_binding() {
    let (descriptor, context, mut source, mut sink, guard) = fixture(b"abcdefghij");
    let mut original = session(&descriptor, &context, &guard);
    original
        .transfer_next(3, &guard, &mut source, &mut sink)
        .expect("first chunk");
    original.pause(true).expect("disconnect");
    let checkpoint = original.checkpoint();
    let checkpoint = serde_json::from_str(&serde_json::to_string(&checkpoint).expect("serialize"))
        .expect("deserialize");
    let mut refreshed = context.clone();
    refreshed.session_binding = "session-2".into();
    refreshed.connection_epoch = 2;
    let mut restored = TransferSession::restore(
        checkpoint,
        descriptor.clone(),
        refreshed,
        5,
        CoreLimits::default(),
        &guard,
        &source,
        &mut sink,
    )
    .expect("restore");
    assert_eq!(restored.completed_bytes(), 4);
    assert_eq!(sink.reads, 1, "restore verifies every saved range");
    while restored
        .transfer_next(6, &guard, &mut source, &mut sink)
        .expect("resume")
    {}
    restored
        .verify(&sha256(b"abcdefghij"), 7, &guard, &source, &mut sink)
        .expect("verify");
    assert_eq!(
        sink.reads, 4,
        "whole digest gets a sequential replay, not digest concatenation"
    );
    restored
        .commit(8, &guard, &source, &mut sink)
        .expect("commit");
    for mutate in 0..4 {
        let mut wrong_descriptor = descriptor.clone();
        let mut wrong_context = context.clone();
        match mutate {
            0 => wrong_descriptor.identity.source_id = "different-source".into(),
            1 => wrong_descriptor.source.version = "different-version".into(),
            2 => wrong_descriptor.sink.binding_generation += 1,
            _ => {
                wrong_context.actor = TransferActor::ServerMember {
                    member_id: "server-member".into(),
                    device_id: "device-2".into(),
                }
            }
        }
        assert!(matches!(
            TransferSession::restore(
                original.checkpoint(),
                wrong_descriptor,
                wrong_context,
                5,
                CoreLimits::default(),
                &guard,
                &source,
                &mut sink
            ),
            Err(CoreError::Conflict)
        ));
    }
    assert!(matches!(
        TransferSession::restore(
            original.checkpoint(),
            descriptor.clone(),
            context.clone(),
            1000,
            CoreLimits::default(),
            &guard,
            &source,
            &mut sink
        ),
        Err(CoreError::Expired)
    ));
    sink.chunks.insert(0, b"BAD!".to_vec());
    assert!(matches!(
        TransferSession::restore(
            original.checkpoint(),
            descriptor,
            context,
            5,
            CoreLimits::default(),
            &guard,
            &source,
            &mut sink
        ),
        Err(CoreError::Integrity)
    ));
}

#[test]
fn restored_verified_checkpoint_reverifies_original_stage_without_recopy_or_early_commit() {
    let bytes = b"abcdefghij";
    let (descriptor, context, mut source, mut sink, guard) = fixture(bytes);
    let mut original = session(&descriptor, &context, &guard);
    while original
        .transfer_next(3, &guard, &mut source, &mut sink)
        .unwrap()
    {}
    original
        .verify_received(4, &guard, &source, &mut sink)
        .unwrap();
    let checkpoint = original.checkpoint();
    assert_eq!(checkpoint.state, UnifiedTransferState::Verifying);
    assert_eq!(checkpoint.verified_sha256, Some(sha256(bytes)));
    let writes = sink.writes;
    let mut restored = TransferSession::restore(
        checkpoint,
        descriptor.clone(),
        context,
        5,
        CoreLimits::default(),
        &guard,
        &source,
        &mut sink,
    )
    .unwrap();
    assert_eq!(restored.state(), UnifiedTransferState::Admitted);
    assert!(restored.checkpoint().verified_sha256.is_none());
    assert!(matches!(
        restored.commit(6, &guard, &source, &mut sink),
        Err(CoreError::InvalidState)
    ));
    assert!(!restored
        .transfer_next(6, &guard, &mut source, &mut sink)
        .unwrap());
    assert_eq!((sink.writes, sink.commits), (writes, 0));
    let reads = sink.reads;
    restored
        .verify_received(7, &guard, &source, &mut sink)
        .unwrap();
    assert_eq!(
        sink.reads - reads,
        bytes.len().div_ceil(descriptor.chunk_bytes as usize),
        "the restored session must do its own complete verification read"
    );
    let receipt = restored.commit(8, &guard, &source, &mut sink).unwrap();
    assert_eq!(receipt.identity, descriptor.identity);
    assert_eq!((sink.writes, sink.commits), (writes, 1));
}

#[test]
fn current_revocation_stops_write_resume_and_final_commit() {
    let (descriptor, context, mut source, mut sink, guard) = fixture(b"abcd");
    let mut session = session(&descriptor, &context, &guard);
    guard.denied.set(Some(AuthorizationPoint::WriteStaging));
    assert_eq!(
        session.transfer_next(3, &guard, &mut source, &mut sink),
        Err(CoreError::Revoked)
    );
    assert_eq!(session.state(), UnifiedTransferState::Revoked);
    assert_eq!(sink.writes, 0);
    guard.denied.set(None);
    let mut session = TransferSession::enqueue(
        descriptor.clone(),
        context.clone(),
        "stage-2".into(),
        1000,
        1,
        CoreLimits::default(),
        &guard,
    )
    .expect("enqueue");
    session.admit(2, &guard).expect("admit");
    session
        .transfer_next(3, &guard, &mut source, &mut sink)
        .expect("chunk");
    guard.denied.set(Some(AuthorizationPoint::Resume));
    assert!(matches!(
        TransferSession::restore(
            session.checkpoint(),
            descriptor,
            context,
            4,
            CoreLimits::default(),
            &guard,
            &source,
            &mut sink
        ),
        Err(CoreError::Revoked)
    ));
    guard.denied.set(None);
    session
        .verify(&sha256(b"abcd"), 4, &guard, &source, &mut sink)
        .expect("verify");
    guard.denied.set(Some(AuthorizationPoint::Commit));
    assert_eq!(
        session.commit(5, &guard, &source, &mut sink),
        Err(CoreError::Revoked)
    );
    assert!(sink.published.is_none());
}

#[test]
fn lost_ack_and_restart_query_receipt_without_repeating_the_effect() {
    let (descriptor, context, mut source, mut sink, guard) = fixture(b"abcd");
    let mut original = session(&descriptor, &context, &guard);
    original
        .transfer_next(3, &guard, &mut source, &mut sink)
        .expect("chunk");
    original
        .verify(&sha256(b"abcd"), 4, &guard, &source, &mut sink)
        .expect("verify");
    sink.lose_ack = true;
    assert_eq!(
        original.commit(5, &guard, &source, &mut sink),
        Err(CoreError::EffectUncertain)
    );
    assert_eq!(original.state(), UnifiedTransferState::EffectUncertain);
    assert!(original.receipt().is_none());
    let mut restored = TransferSession::restore(
        original.checkpoint(),
        descriptor,
        context,
        6,
        CoreLimits::default(),
        &guard,
        &source,
        &mut sink,
    )
    .expect("restart");
    assert_eq!(restored.cancel(), Err(CoreError::InvalidState));
    assert_eq!(
        restored.commit(7, &guard, &source, &mut sink),
        Err(CoreError::InvalidState)
    );
    let receipt = sink.receipt.take();
    assert_eq!(
        restored
            .recover_receipt(7, &guard, &mut sink)
            .expect("missing"),
        None
    );
    assert_eq!(restored.state(), UnifiedTransferState::EffectUncertain);
    sink.receipt = receipt;
    assert!(restored
        .recover_receipt(8, &guard, &mut sink)
        .expect("recover")
        .is_some());
    assert_eq!(sink.commits, 1);
    assert_eq!(restored.state(), UnifiedTransferState::Completed);
}

#[test]
fn incorrect_whole_digest_source_version_and_receipt_fail_closed() {
    for case in 0..3 {
        let (descriptor, context, mut source, mut sink, guard) = fixture(b"abcd");
        let mut session = session(&descriptor, &context, &guard);
        session
            .transfer_next(3, &guard, &mut source, &mut sink)
            .expect("chunk");
        if case == 0 {
            assert_eq!(
                session.verify(&sha256(b"DIFF"), 4, &guard, &source, &mut sink),
                Err(CoreError::Integrity)
            );
            assert_eq!(session.state(), UnifiedTransferState::Failed);
        } else {
            session
                .verify(&sha256(b"abcd"), 4, &guard, &source, &mut sink)
                .expect("verify");
            if case == 1 {
                source.snapshot.object.version = "changed".into();
                assert_eq!(
                    session.commit(5, &guard, &source, &mut sink),
                    Err(CoreError::Conflict)
                );
                assert!(sink.published.is_none());
            } else {
                sink.wrong_receipt = true;
                assert_eq!(
                    session.commit(5, &guard, &source, &mut sink),
                    Err(CoreError::ReceiptMismatch)
                );
                assert_eq!(session.state(), UnifiedTransferState::EffectUncertain);
                assert!(session.receipt().is_none());
            }
        }
    }
}

#[test]
fn descriptor_protocol_and_serialization_golden_vector_are_stable() {
    let (mut descriptor, context, _, _, guard) = fixture(b"abc");
    let actor_json = serde_json::to_string(&context.actor).expect("actor");
    assert_eq!(
        actor_json,
        r#"{"kind":"server_member","member_id":"server-member","device_id":"device-1"}"#
    );
    assert!(serde_json::from_str::<TransferActor>(r#"{"kind":"server_member","member_id":"server-member","device_id":"device-1","role":"owner"}"#).is_err());
    descriptor.identity.protocol_version = 2;
    assert!(descriptor.validate().is_err());
    assert!(matches!(
        TransferSession::enqueue(
            descriptor.clone(),
            context.clone(),
            "stage".into(),
            100,
            1,
            CoreLimits::default(),
            &guard
        ),
        Err(CoreError::InvalidContract)
    ));
    descriptor.identity.protocol_version = 1;
    let limits = CoreLimits {
        max_object_bytes: 2,
        ..CoreLimits::default()
    };
    assert!(matches!(
        TransferSession::enqueue(descriptor, context, "stage".into(), 100, 1, limits, &guard),
        Err(CoreError::LimitExceeded)
    ));
}

#[test]
fn capability_negotiation_and_public_errors_are_bounded_and_fail_closed() {
    let host = TransferCapabilities {
        protocol_version: 1,
        max_chunk_bytes: 1_048_576,
        max_parallel_files: 2,
        max_in_flight_chunks: 4,
        max_in_flight_bytes: 4_194_304,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
    };
    let mut client = TransferCapabilities {
        protocol_version: 1,
        max_chunk_bytes: 65_536,
        max_parallel_files: 1,
        max_in_flight_chunks: 2,
        max_in_flight_bytes: 131_072,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
    };
    assert_eq!(host.negotiate(&client).expect("safe intersection"), client);
    client.protocol_version = 2;
    assert!(host.negotiate(&client).is_err());
    for error in [
        CoreError::AuthorizationDenied,
        CoreError::Revoked,
        CoreError::Conflict,
        CoreError::Integrity,
        CoreError::EffectUncertain,
        CoreError::SourceUnavailable,
        CoreError::StorageUnavailable,
        CoreError::ReceiptMismatch,
    ] {
        let envelope = error
            .envelope("0123456789abcdef0123456789abcdef")
            .expect("public envelope");
        envelope.validate().expect("valid");
        assert!(envelope.safe_params.is_empty());
        assert_eq!(
            envelope.retryability == yichen_contracts::Retryability::Automatic,
            error.retryable()
        );
    }
}

#[test]
fn cancelled_paused_and_tampered_staging_cannot_be_published() {
    let (descriptor, context, mut source, mut sink, guard) = fixture(b"abcd");
    let mut session = session(&descriptor, &context, &guard);
    session.pause(false).expect("pause");
    assert_eq!(
        session.transfer_next(3, &guard, &mut source, &mut sink),
        Err(CoreError::InvalidState)
    );
    session.cancel().expect("cancel");
    assert_eq!(
        session.verify(&sha256(b"abcd"), 4, &guard, &source, &mut sink),
        Err(CoreError::InvalidState)
    );
    let mut session = TransferSession::enqueue(
        descriptor,
        context,
        "stage-2".into(),
        1000,
        1,
        CoreLimits::default(),
        &guard,
    )
    .expect("enqueue");
    session.admit(2, &guard).expect("admit");
    session
        .transfer_next(3, &guard, &mut source, &mut sink)
        .expect("chunk");
    session
        .verify(&sha256(b"abcd"), 4, &guard, &source, &mut sink)
        .expect("stream digest");
    sink.chunks.insert(0, b"BAD!".to_vec());
    assert_eq!(
        session.commit(5, &guard, &source, &mut sink),
        Err(CoreError::Integrity)
    );
    assert!(
        sink.published.is_none(),
        "domain commit verifies staged content before publication"
    );
}
