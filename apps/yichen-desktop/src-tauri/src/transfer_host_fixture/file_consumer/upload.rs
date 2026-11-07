use super::*;

pub(super) fn finish_before_first_send(host: &NativeApp, member: &NativeApp, known: &mut KnownWorkspaceConnection, context: &ServerHostContext,
    authorization: &PostgresServerAuthorizationStore, owner: &TrustedLocalOwnerContext,
    request: &WorkspaceTransferUploadRequest, shared: &Path, bytes: &[u8], budget: &Budget)
    -> (yichen_contracts::WorkspaceTransferTaskView, Instant, u64) {
    let (gate, entered, mut release) = FileConsumerTestGate::new(&request.operation_id, None);
    member.app.state::<DesktopInterconnectState>().file_transfers.set_before_finish_gate(gate.clone());
    let (accepted, initial_stage) = initial_ticket::current_revocation_keeps_original_admission(
        host, member, known, context, authorization, owner, request, shared, budget);
    entered.recv_timeout(budget.limit(Duration::from_secs(20))).expect("actual upload reached its original durable Finish CAS");
    let domain = captured_owner_domain(member.app.handle(), &member.scope).unwrap();
    let original = domain.manager.lookup_native_upload_finish(&domain.actor, &request.operation_id).unwrap().unwrap();
    assert_eq!(original.descriptor.identity, accepted.task.identity);
    assert_eq!(original.sha256, hex(&Sha256::digest(bytes)));
    let authoritative = current_original(member, known, &accepted.task.identity);
    assert_eq!(authoritative.state, UnifiedTransferState::Transferring);
    assert_eq!(authoritative.verified_bytes, bytes.len() as u64);
    assert_eq!(authoritative.revision, original.expected_revision);
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let original_task = journal.canonical_task(&accepted.task.identity).unwrap().unwrap();
    assert_eq!(original_task.staging_id, initial_stage, "original stage survives initial-ticket cap release and current rebind");
    assert!(original_task.receipt.is_none());
    assert!(!shared.join(&request.name).exists(), "Finish intent is not an effect or receipt");
    println!("T3 original held upload before Finish: {}", host_io_sample(host, context, &accepted.task.identity));
    drop(journal);
    drop(domain);
    release.release();
    let completed = assert_completed(member, &accepted.task.identity, bytes, budget);
    let receipt_observed = (Instant::now(), ipc::unix_time_ms().unwrap());
    let domain = captured_owner_domain(member.app.handle(), &member.scope).unwrap();
    assert_eq!(domain.manager.lookup_native_upload_finish(&domain.actor, &request.operation_id).unwrap(), Some(original),
        "current Query revision continues the original Finish without rewriting its intent");
    assert_eq!(gate.count(None), 1);
    assert_eq!(fs::read(shared.join(&request.name)).unwrap(), bytes);
    (completed, receipt_observed.0, receipt_observed.1)
}
