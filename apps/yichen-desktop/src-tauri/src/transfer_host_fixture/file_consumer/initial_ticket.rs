use super::*;
use yichen_contracts::{ServerAuthorizationMutation,
    ServerAuthorizationSnapshot, ServerAuthorizationWriteRequest, ServerFileAction,
    UnifiedTransferIdentity, UNIFIED_TRANSFER_PROTOCOL_VERSION, WorkspaceTransferTaskView};
use yichen_server::ServerAuthorizationActor;

pub(super) fn current_revocation_keeps_original_admission(host: &NativeApp, member: &NativeApp,
    known: &mut KnownWorkspaceConnection, context: &ServerHostContext,
    authorization: &PostgresServerAuthorizationStore, owner: &TrustedLocalOwnerContext,
    request: &WorkspaceTransferUploadRequest, shared: &Path, budget: &Budget)
    -> (WorkspaceTransferTaskView, String) {
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (gate, entered, mut release) = FileConsumerTestGate::new(&request.operation_id, None);
    runtime.set_initial_ticket_gate(gate.clone());
    let app = member.app.handle().clone();
    let input = request.clone();
    let journal = host.app.state::<DesktopPostgresState>()
        .transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let actor = ServerAuthorizationActor::LocalOwner(owner.clone());
    let member_id = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let original = authorization.load_member_authorization(&actor, &member_id, ipc::unix_time_ms().unwrap()).unwrap();
    let mut denied = original.snapshot.clone();
    let rule = denied.file_rules.iter_mut().find(|rule| rule.rule_id == "consumer-files").unwrap();
    assert!(rule.allow.contains(&ServerFileAction::CreateFile));
    rule.allow.retain(|action| *action != ServerFileAction::CreateFile);
    denied.validate().unwrap();
    let (mut observer, unused) = host.app.state::<DesktopPostgresState>()
        .connect_local_file_owner_clients_for_scope(&host.scope).unwrap();
    drop(unused);
    let before = std::thread::scope(|threads| {
        let sending = threads.spawn(move || commands::handle_upload(&app,
            test_command("workspace.transfer.upload", "initial ticket requires current directory qualification", input)));
        entered.recv_timeout(budget.limit(Duration::from_secs(15)))
            .expect("the original admitted upload reached its pre-ticket qualification boundary");
        let native = original_binding(member, &request.operation_id);
        assert!(native.descriptor.is_none(), "unknown initial reply is not a native acceptance descriptor");
        let identity = UnifiedTransferIdentity { protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
            source_id: known.workspace_id.clone(),
            transfer_id: operation_digest(&(&known.workspace_id, &native.actor, &request.operation_id)).unwrap(),
            idempotency_key: request.operation_id.clone() };
        let before = journal.canonical_task_by_operation(&identity).unwrap().unwrap();
        assert_eq!(before.descriptor.identity, identity);
        assert_eq!(before.progress.state, UnifiedTransferState::Admitted);
        assert_eq!(before.progress.verified_bytes, 0);
        assert!(before.receipt.is_none());
        assert!(before.disconnected_at_unix_ms.is_none());
        assert_eq!(ticket_count(&mut observer, &identity), 0);
        write_snapshot(authorization, &actor, &member_id, original.revision, denied);
        release.release();
        assert_eq!(sending.join().expect("the owned admission caller returned").err(), Some("transfer.effect_uncertain"),
            "post-admission qualification failure cannot claim zero intake");
        let after = journal.canonical_task(&identity).unwrap().unwrap();
        assert_eq!(after.descriptor, before.descriptor);
        assert_eq!(after.staging_id, before.staging_id);
        assert_eq!(after.accepted_sequence, before.accepted_sequence);
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.progress, before.progress);
        assert!(after.disconnected_at_unix_ms.is_none(), "policy rejection is not network loss");
        assert_eq!(ticket_count(&mut observer, &identity), 0, "a currently denied task received no first ticket");
        let io = host_io_sample(host, context, &identity);
        println!("T4 initial ticket current-revocation held IO: {io}");
        assert_eq!(io["task"]["held_io"], false);
        assert_eq!(io["task"]["range_idle"], true);
        let queried = current_original(member, known, &identity);
        assert_eq!(queried.identity, identity);
        assert_eq!(queried.accepted_sequence, before.accepted_sequence);
        assert_eq!(queried.state, UnifiedTransferState::Admitted);
        assert!(!shared.join(&request.name).exists());
        before
    });
    let denied_current = authorization.load_member_authorization(&actor, &member_id, ipc::unix_time_ms().unwrap()).unwrap();
    write_snapshot(authorization, &actor, &member_id, denied_current.revision, original.snapshot);
    let accepted = upload(member, request);
    assert_eq!(accepted.task.identity, before.descriptor.identity);
    assert_eq!(accepted.task.accepted_sequence, before.accepted_sequence);
    assert_eq!(gate.count(None), 1, "original-op continuation did not prepare a second Host upload");
    (accepted, before.staging_id)
}

fn write_snapshot(authorization: &PostgresServerAuthorizationStore, actor: &ServerAuthorizationActor,
    member_id: &str, revision: u64, snapshot: ServerAuthorizationSnapshot) {
    authorization.write(actor, &ServerAuthorizationWriteRequest { operation_id: ipc::random_hex(16).unwrap(),
        trace_id: TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap()).unwrap().trace_id,
        mutation: ServerAuthorizationMutation::EditMember { member_id: member_id.into(), expected_revision: revision, snapshot } },
        ipc::unix_time_ms().unwrap()).unwrap();
}
