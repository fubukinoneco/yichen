use super::*;
use std::path::PathBuf;
use yichen_contracts::{TransferActor, TransferChecksumAlgorithm, TransferDirection, TransferReceivedStreamClaims,
    TransferResumeState, UnifiedTransferIdentity, UnifiedTransferState};
use super::super::{native_tests::WorkerStop, preparation::{ReceiverRequest, prepare}, source::HeldSource};

struct Guard { descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext }
impl AuthorizationGuard for Guard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if context == &self.context && descriptor == &self.descriptor { Ok(()) } else { Err(CoreError::Revoked) }
    }
}

#[test]
#[ignore = "owned normal-worker fixture; run only in the consolidated native slot"]
fn original_publication_without_security_ack_stays_uncertain_across_cold_queries() {
    let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit production worker"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let root = workspace.join(".validation").join(format!("thin-publication-security-{}",
        yichen_interconnect::client::random_hex::<16>().unwrap()));
    std::fs::create_dir_all(root.join("output")).unwrap();
    let root = root.canonicalize().unwrap();
    assert!(root.starts_with(workspace.join(".validation")));
    let bytes = b"same bytes are not permission completion proof";
    let source_path = root.join("source.bin");
    let destination = root.join("output/download.bin");
    std::fs::write(&source_path, bytes).unwrap();
    let (stop, native) = WorkerStop::start(&root, &executable, "publication_security_dispatch");
    let source = HeldSource::open(&native, &source_path, &"c".repeat(64)).unwrap();
    let source_snapshot = source.describe().unwrap();
    let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() };
    let sha256 = yichen_transfer::integrity::sha256(bytes);
    let request = || ReceiverRequest { source_id: "fixture-source", actor: &actor, storage_owner: "fixture-native-owner",
        operation_id: "original-publication-operation", source: Some(&source_snapshot.object), published_source: None,
        total_bytes: Some(bytes.len() as u64), expected_sha256: Some(&sha256) };
    let prepared = prepare(&native, request(), &destination).unwrap();
    let original = prepared.preparation().clone();
    let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
        source_id: "fixture-source".into(), transfer_id: "original-publication-task".into(),
        idempotency_key: original.operation_id.clone() }, direction: TransferDirection::Download,
        source: source_snapshot.object.clone(), sink: original.receiver.destination.clone(), total_bytes: bytes.len() as u64,
        chunk_bytes: 1_048_576, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha256.clone()) };
    let context = AuthenticatedTransferContext { source_id: "fixture-source".into(), actor: actor.clone(),
        session_binding: "fixture-session".into(), connection_epoch: 1 };
    let guard = Arc::new(Guard { descriptor: descriptor.clone(), context: context.clone() });
    let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
    let mut session = TransferSession::restore(TransferResumeState { descriptor: descriptor.clone(), actor: actor.clone(),
        staging_id: original.receiver.preparation_id.clone(), state: UnifiedTransferState::Admitted,
        verified_chunks: vec![], verified_sha256: None, expires_at_unix_ms: 100_000 }, descriptor.clone(), context.clone(),
        1, Default::default(), guard.as_ref(), &source, &mut sink).unwrap();
    session.receive_chunk(&descriptor.source.version, 0, bytes, &sha256, 1, guard.as_ref(), &mut sink).unwrap();
    assert_eq!(sink.verify_received_and_reserve(&mut session, 1, &source).unwrap(), sha256);
    sink.record_acceptance(TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims { protocol_version: 1,
        descriptor: descriptor.clone(), context: context.clone(), ticket_id: "fixture-ticket".into(),
        receiver: original.receiver.clone(), sha256: sha256.clone() }, accepted_revision: 2, accepted_at_unix_ms: 1 }).unwrap();
    sink.fault_rename_without_publication_security().unwrap();
    drop(session); drop(sink); drop(source); drop(native); stop.finish(); drop(stop);
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);

    let (stop, native) = WorkerStop::start(&root, &executable, "publication_security_cold_query");
    let prepared = prepare(&native, request(), &destination).unwrap();
    assert_eq!(prepared.preparation(), &original);
    let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
    assert!(!sink.has_stage());
    assert_eq!(sink.lookup_receipt(&descriptor, &context), Err(CoreError::EffectUncertain));
    assert_eq!(sink.commit(CommitRequest { descriptor: &descriptor, staging_id: &original.receiver.preparation_id,
        sha256: &sha256 }, &context, guard.as_ref()), Err(CoreError::EffectUncertain));
    let facts = sink.record.facts();
    assert!(facts.dispatched && facts.publication_security_required && !facts.publication_security_applied);
    assert!(facts.receipt.is_none());
    assert_eq!(facts.preparation.as_ref().unwrap().operation_id, original.operation_id);
    drop(sink); drop(native); stop.finish(); drop(stop);
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    println!("F20 thin unknown fixture retained: {}", root.display());
}
