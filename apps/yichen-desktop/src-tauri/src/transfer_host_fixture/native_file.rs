// Real host root/A1 preparation and canonical H2 file effects.
use super::*;

pub(super) struct NativeFileInputs {
    bytes: Vec<u8>,
    operation: String,
    revoked_operation: String,
    device_revoke_operation: String,
}

impl NativeFileInputs {
    pub(super) fn new() -> Self {
        let inputs = Self {
            bytes: (0..180_003_u32).map(|i| (i.wrapping_mul(17) % 251) as u8).collect(),
            operation: ipc::random_hex(16).unwrap(),
            revoked_operation: ipc::random_hex(16).unwrap(),
            device_revoke_operation: ipc::random_hex(16).unwrap(),
        };
        // Only grammar is checked here. Runtime references still come from
        // the real member's A1-qualified native enter_root below.
        let workspace = ipc::random_hex(16).unwrap();
        let session = ipc::random_hex(16).unwrap();
        let parent = ipc::random_hex(32).unwrap();
        for revoked in [false, true] {
            let action = inputs.enqueue(&parent, revoked);
            action.validate().expect("static synthetic FileUpload DTO");
            control::request_for_action(&workspace, &session, &action).expect("actual transfer client wire builder")
                .validate_wire_size().expect("static synthetic FileUpload wire grammar");
        }
        let identity = yichen_contracts::UnifiedTransferIdentity { protocol_version:1, source_id:workspace.clone(),
            transfer_id:ipc::random_hex(16).unwrap(), idempotency_key:inputs.operation.clone() };
        for action in [Action::Pause { identity:identity.clone(), expected_revision:1 },
            Action::RenewTicket { identity:identity.clone() }, Action::Query { identity:identity.clone() },
            Action::Resume { identity:identity.clone(), expected_revision:2 },
            Action::FinishUpload { identity, expected_revision:3 }] {
            action.validate().expect("static synthetic FileUpload lifecycle DTO");
            control::request_for_action(&workspace, &session, &action).expect("actual lifecycle wire builder")
                .validate_wire_size().expect("static synthetic FileUpload lifecycle wire grammar");
        }
        inputs
    }

    fn enqueue(&self, parent_ref: &str, revoked: bool) -> Action {
        Action::Enqueue { request: TransferEnqueueRequest {
            operation_id: if revoked { &self.revoked_operation } else { &self.operation }.clone(),
            chunk_bytes: 65_536,
            resource: TransferResourceRequest::FileUpload {
                parent_ref: parent_ref.into(),
                name: if revoked { "must-not-be-published.bin" } else { "received.bin" }.into(),
                overwrite: None,
                // Synthetic byte-buffer source, not a native picker or source capture.
                source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "fixture-byte-buffer".into(),
                    version: crate::pixel_ai_appearance_cache::digest(&self.bytes), binding_generation: 1 },
                total_bytes: self.bytes.len() as u64,
            },
        } }
    }
}

pub(super) fn native_file_upload(host: &NativeApp, member: &NativeApp, known: &mut KnownWorkspaceConnection,
    context: &Arc<ServerHostContext>, authorization: &PostgresServerAuthorizationStore,
    local_owner: &TrustedLocalOwnerContext, root: &Path, inputs: &NativeFileInputs, terminal_worker: bool) {
    use yichen_contracts::{LocalFileDirectoryBindingRequest, LocalFileDirectoryCatalogState, LocalFileEffectState,
        ServerAuthorizationMutation, ServerAuthorizationWriteRequest, ServerFileAction, ServerFileAuthorizationRule};
    let files = root.join("native-files");
    fs::create_dir(&files).unwrap();
    let files = files.canonicalize().unwrap();
    let domain = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
    let connected = yichen_file_native::ConnectedRoot { path:files.clone(), source:files.as_os_str().into(), label:"Synthetic host root".into(), network:false };
    let configured = domain.manager.configure_root(&domain.actor, "file-root", "host-files", &connected, false, None, false).unwrap();
    let private = domain.manager.configure_private_control(&domain.actor, "file-private", "host-files").unwrap();
    assert!(private.private_control.is_some());
    // Simulate only this fixture's discovered mapped-drive topology instead of opening a whole drive.
    let (mut fixture_db, extra_db) = host.app.state::<DesktopPostgresState>()
        .connect_local_file_owner_clients_for_scope(&host.scope).unwrap();
    drop(extra_db);
    assert_eq!(fixture_db.execute(
        "UPDATE yichen_local_files.roots SET binding_json = jsonb_set(binding_json, '{source_kind}', $3::jsonb, true) WHERE root_id = $1 AND security_generation = $2",
        &[&configured.root_id, &i64::try_from(configured.security_generation).unwrap(),
            &serde_json::to_value(yichen_local_files::RootSourceKind::MappedDrive).unwrap()],
    ).unwrap(), 1, "only this fixture's exact owned source becomes mapped");
    drop(fixture_db);
    let owner_root = domain.manager.enter_root(&domain.actor, "host-files", ipc::unix_time_ms().unwrap()).unwrap();
    let registered = tauri::async_runtime::block_on(crate::local_file_commands::local_files_register_directory_binding(
        host.app.handle().clone(), LocalFileDirectoryBindingRequest {
            operation_id: "file-directory-bind".into(), directory_ref: owner_root.entry_ref,
            expected_revision: owner_root.revision, display_name: "Synthetic host directory".into(),
        },
    )).unwrap();
    assert_eq!(registered.effect.state, LocalFileEffectState::Applied);
    assert_eq!(registered.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let target = registered.target.expect("confirmed directory permission target");
    assert_eq!(target.root_security_generation, configured.security_generation);
    assert!(target.directory_anchor.starts_with("loc:"));
    let directory_anchor = target.directory_anchor;
    let actor = ServerAuthorizationActor::LocalOwner(local_owner.clone());
    let id = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let current = authorization.load_member_authorization(&actor, &id, ipc::unix_time_ms().unwrap()).unwrap();
    let mut snapshot = current.snapshot;
    snapshot.file_rules.push(ServerFileAuthorizationRule { rule_id:"host-file-upload".into(), root_id:target.root_id,
        root_security_generation:target.root_security_generation, definition_version:target.definition_version,
        directory_anchor:directory_anchor.clone(), include_descendants:true, allow:vec![ServerFileAction::List, ServerFileAction::CreateFile], deny:vec![] });
    authorization.write(&actor, &ServerAuthorizationWriteRequest { operation_id:"file-allow-upload".into(), trace_id:"host-fixture".into(),
        mutation:ServerAuthorizationMutation::EditMember { member_id:id, expected_revision:current.revision, snapshot } }, ipc::unix_time_ms().unwrap()).unwrap();
    let cached = member.app.state::<DesktopInterconnectState>().cached_remote_session(&known.workspace_id, &member.scope.native.owner_person_id,
        &member.scope.native.device_id, &context.license.claims.tls_certificate_sha256, ipc::unix_time_ms().unwrap()).unwrap().unwrap();
    let (mut session, _) = context.session_store.refresh_current_session(&cached.session_id).unwrap();
    let epoch_digest = Sha256::digest(host.scope.epoch.as_bytes());
    let mut epoch = [0; 8];
    epoch.copy_from_slice(&epoch_digest[..8]);
    let member_domain = domain.for_authenticated_server_session(&session, u64::from_be_bytes(epoch).max(1)).unwrap();
    let parent = member_domain.manager.enter_published_directory(&member_domain.actor, &directory_anchor, ipc::unix_time_ms().unwrap()).unwrap();
    let bytes = inputs.bytes.clone();
    let action = inputs.enqueue(&parent.entry_ref, false);
    action.validate().expect("synthetic byte-buffer FileUpload DTO");
    let result = control::manage(&member.app.state::<DesktopIdentityState>(), &member.app.state::<DesktopInterconnectState>(), known, &member.scope, &action).unwrap();
    let Response::Enqueued { binding, ticket, task:admitted } = result.response.unwrap() else { panic!("file enqueue"); };
    let io = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let binary = io.block_on(BinaryDataClient::connect(result.endpoint, &result.pinned, BinaryDataLimits::default())).unwrap();
    let first = BinaryRangeRequest { transfer_id:binding.descriptor.identity.transfer_id.clone(), object:binding.descriptor.sink.clone(),
        direction:TransferDirection::Upload, offset:0, length:65_536 };
    let first_digest = crate::pixel_ai_appearance_cache::digest(&bytes[..65_536]);
    assert_eq!(io.block_on(binary.upload(ticket.bearer.expose(), &first, &bytes[..65_536], &first_digest)).unwrap(), first_digest);
    let received = task(member.action(known, Action::Query { identity:admitted.identity.clone() }).unwrap());
    assert_eq!(received.verified_bytes, 65_536);
    let paused = task(member.action(known, Action::Pause { identity:received.identity.clone(), expected_revision:received.revision }).unwrap());
    assert_eq!(paused.state, UnifiedTransferState::Paused);
    drop(binary);
    assert_eq!(member.action(known, Action::RenewTicket { identity:paused.identity.clone() }).err(),
        Some("transfer.source_unavailable"), "paused upload IO is released before ticket renewal");
    let still_paused = task(member.action(known, Action::Query { identity:paused.identity.clone() }).unwrap());
    assert_eq!(still_paused.state, UnifiedTransferState::Paused, "failed ticket renewal does not resume a paused upload");
    let transfer = context.transfer_runtime.get().unwrap().as_ref().unwrap().clone();
    transfer.check_paused_restore_qualification(&paused.identity, &session).unwrap();
    let same_context_resume = Action::Resume { identity:paused.identity.clone(), expected_revision:still_paused.revision };
    transfer.lose_next_restore_ack(&paused.identity).unwrap();
    assert_eq!(member.action(known, same_context_resume.clone()).err(), Some("transfer.storage_unavailable"),
        "only the exact original restore save ACK is lost after the real PG write");
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let durable = journal.canonical_task(&paused.identity).unwrap().unwrap();
    assert_eq!(durable.progress.state, UnifiedTransferState::Admitted);
    assert!(durable.revision > still_paused.revision);
    assert_eq!(durable.accepted_sequence, admitted.accepted_sequence);
    assert_eq!(durable.progress.verified_bytes, received.verified_bytes);
    assert!(durable.receipt.is_none());
    assert!(!transfer.hosted_upload_io_ready(&paused.identity).unwrap(), "unknown restoration does not expose the original task IO");
    drop(journal);
    let Response::Ticket { binding:resumed, ticket:renewed } = member.action(known, same_context_resume.clone()).unwrap()
        else { panic!("explicit same-task Resume cold-restores the original task"); };
    assert_eq!(binding.descriptor, resumed.descriptor);
    assert_eq!(binding.context, resumed.context, "same-context restore retains the original authenticated binding");
    assert_ne!(ticket.ticket_id, renewed.ticket_id);
    let rechecked = task(member.action(known, Action::Query { identity:admitted.identity.clone() }).unwrap());
    assert_eq!(rechecked.verified_bytes, received.verified_bytes, "cold restore rechecks the real persisted range");
    assert_eq!(rechecked.accepted_sequence, admitted.accepted_sequence);
    let replayed = task(member.action(known, same_context_resume).unwrap());
    assert_eq!(replayed.revision, rechecked.revision, "repeating the original Resume returns the same restored task revision");
    let retained = transfer.retain_actual_upload_sink(&rechecked.identity).unwrap();
    assert_eq!(retained.storage_owner_for_session(&transfer, &session).unwrap(), host.scope.native.owner_person_id);
    let paused = task(member.action(known, Action::Pause { identity:rechecked.identity.clone(), expected_revision:rechecked.revision }).unwrap());
    let runtime = member.app.state::<DesktopInterconnectState>();
    runtime.invalidate_remote_session(&known.workspace_id).unwrap();
    let (_, _, refreshed) = authenticate_known_workspace_scoped(&member.app.state::<DesktopIdentityState>(),
        &runtime, known, &member.scope).unwrap();
    WorkspaceConnectionStore::replace_if_current(&member.scope.profile, known, refreshed.clone()).unwrap();
    *known = refreshed;
    runtime.drain_owned_source_work(Duration::from_secs(60)).unwrap();
    let current = runtime.cached_remote_session(&known.workspace_id, &member.scope.native.owner_person_id,
        &member.scope.native.device_id, &context.license.claims.tls_certificate_sha256, ipc::unix_time_ms().unwrap()).unwrap().unwrap();
    let (current, _) = context.session_store.refresh_current_session(&current.session_id).unwrap();
    assert_ne!(session.session_id, current.session_id, "the normal account caller establishes a new session");
    assert_eq!(session.member_id, current.member_id);
    assert_eq!(session.device_id, current.device_id);
    assert_eq!(retained.storage_owner_for_session(&transfer, &current).err(),
        Some(yichen_transfer::core::CoreError::AuthorizationDenied), "the old native capability cannot be borrowed by the new session");
    let retry = Action::Resume { identity:paused.identity.clone(), expected_revision:paused.revision };
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let original = journal.canonical_task(&paused.identity).unwrap().unwrap();
    assert_eq!(member.action(known, retry.clone()).err(), Some("transfer.conflict"),
        "the retained real writer must prevent a second native writer open");
    assert!(!transfer.hosted_upload_io_ready(&paused.identity).unwrap(), "all old task Arcs now see unavailable IO");
    let failed = journal.canonical_task(&paused.identity).unwrap().unwrap();
    assert_eq!(failed.descriptor, original.descriptor);
    assert_eq!(failed.progress, original.progress);
    assert_eq!(failed.revision, original.revision);
    assert_eq!(failed.accepted_sequence, original.accepted_sequence);
    assert!(failed.receipt.is_none());
    assert_eq!(member.action(known, Action::RenewTicket { identity:paused.identity.clone() }).err(),
        Some("transfer.source_unavailable"), "unavailable IO cannot mint a usable renewal");
    drop(retained);
    let Response::Ticket { binding:resumed, ticket:renewed } = member.action(known, retry).unwrap()
        else { panic!("the identical original Resume succeeds only after actual writer release"); };
    assert!(transfer.hosted_upload_io_ready(&paused.identity).unwrap());
    assert_eq!(resumed.descriptor, binding.descriptor);
    assert_eq!(resumed.context.source_id, binding.context.source_id);
    assert_eq!(resumed.context.actor, binding.context.actor);
    assert_eq!(resumed.context.connection_epoch, binding.context.connection_epoch);
    assert_eq!(resumed.context.session_binding, current.session_id);
    session = current;
    drop(journal);
    let binary = io.block_on(BinaryDataClient::connect(result.endpoint, &result.pinned, BinaryDataLimits::default())).unwrap();
    let mut control_ms = Vec::new();
    for (part, bytes) in bytes.chunks(65_536).enumerate() {
        let range = BinaryRangeRequest { transfer_id:resumed.descriptor.identity.transfer_id.clone(), object:resumed.descriptor.sink.clone(),
            direction:TransferDirection::Upload, offset:(part*65_536) as u64, length:bytes.len() as u32 };
        let digest = crate::pixel_ai_appearance_cache::digest(bytes);
        assert_eq!(io.block_on(binary.upload(renewed.bearer.expose(), &range, bytes, &digest)).unwrap(), digest);
        let queried = Instant::now();
        member.action(known, Action::Query { identity:admitted.identity.clone() }).unwrap();
        control_ms.push(queried.elapsed().as_millis());
    }
    let ready = task(member.action(known, Action::Query { identity:admitted.identity.clone() }).unwrap());
    if terminal_worker {
        let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
        drop(binary);
        drop(io);
        terminal_during_canonical_finish(host, member, known, context, &ready, &session);
        let settled = journal.canonical_task(&ready.identity).unwrap().unwrap();
        assert_eq!(settled.progress.state, UnifiedTransferState::Completed);
        assert_eq!(settled.receipt.as_ref().unwrap().sha256, crate::pixel_ai_appearance_cache::digest(&bytes));
        assert_eq!(fs::read(files.join("received.bin")).unwrap(), bytes);
        return;
    }
    member.action(known, Action::FinishUpload { identity:ready.identity.clone(), expected_revision:ready.revision }).unwrap();
    let deadline = Instant::now()+Duration::from_secs(60);
    let committed_receipt = loop {
        let current = member.action(known, Action::Query { identity:ready.identity.clone() }).unwrap();
        if let Response::Task { task:done, receipt:Some(receipt), .. } = current
            && done.state == UnifiedTransferState::Completed {
            assert_eq!(receipt.sha256, crate::pixel_ai_appearance_cache::digest(&bytes));
            assert_eq!(receipt.storage_owner, host.scope.native.owner_person_id);
            break receipt;
        }
        assert!(Instant::now()<deadline, "same file effect must settle without re-enqueue");
        thread::sleep(Duration::from_millis(100));
    };
    let current_domain = domain.for_authenticated_server_session(&session, u64::from_be_bytes(epoch).max(1)).unwrap();
    let parent = current_domain.manager.enter_published_directory(&current_domain.actor, &directory_anchor, ipc::unix_time_ms().unwrap()).unwrap();
    let negative = inputs.enqueue(&parent.entry_ref, true);
    let Response::Enqueued { binding:revoked_binding, ticket:revoked_ticket, task:unstarted } = member.action(known, negative).unwrap()
        else { panic!("a distinct live task is admitted before revoking the current device"); };
    assert_eq!(unstarted.state, UnifiedTransferState::Admitted);
    let revoked_member = &known.member_card.as_ref().unwrap().claims.member_id;
    let current = authorization.load_member_authorization(&actor, revoked_member, ipc::unix_time_ms().unwrap()).unwrap();
    let old_session = member.app.state::<DesktopInterconnectState>().cached_remote_session(
        &known.workspace_id, &member.scope.native.owner_person_id, &member.scope.native.device_id,
        &context.license.claims.tls_certificate_sha256, ipc::unix_time_ms().unwrap()).unwrap().unwrap();
    let directory = yichen_contracts::WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: known.workspace_id.clone(), content_id: "server.conversation".into(),
        action: "conversation.directory".into(), effect: RemoteRequestEffect::ReadOnly,
        idempotency_key: None, arguments: json!({"limit": 10}),
    };
    let old_request = yichen_interconnect::client::capability_request(
        &directory, &old_session, "conversation.read", ipc::unix_time_ms().unwrap()).unwrap();
    let pinned = verify_server_license(&context.license, ipc::unix_time_ms().unwrap()).unwrap();
    let mut old_wire = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).unwrap()
        .connect_candidates(&context.license.claims.candidate_addresses).unwrap();
    let positive = yichen_interconnect::client::exchange_raw(&mut old_wire,
        &RemoteWireRequest::Session { request: Box::new(old_request.clone()) }, &ipc::random_hex(16).unwrap()).unwrap();
    yichen_interconnect::client::session_response(&old_request, positive).unwrap();
    let revocation = authorization.revoke_member_device(&actor, revoked_member, &member.scope.native.device_id,
        current.revision, &inputs.device_revoke_operation, "host-fixture", ipc::unix_time_ms().unwrap()).unwrap();
    assert!(revocation.changed, "the real current A1 owner revokes this originally live device");
    let denied = yichen_interconnect::client::exchange_raw(&mut old_wire,
        &RemoteWireRequest::Session { request: Box::new(old_request.clone()) }, &ipc::random_hex(16).unwrap()).unwrap();
    assert_eq!(yichen_interconnect::client::session_response(&old_request, denied).unwrap_err().code(),
        "remote.session_expired", "the same live Server wire cannot use its revoked member session for conversation reads");
    old_wire.shutdown().unwrap();
    let range = BinaryRangeRequest { transfer_id:revoked_binding.descriptor.identity.transfer_id.clone(), object:revoked_binding.descriptor.sink,
        direction:TransferDirection::Upload, offset:0, length:65_536 };
    let denied = io.block_on(binary.upload(revoked_ticket.bearer.expose(), &range, &bytes[..65_536],
        &crate::pixel_ai_appearance_cache::digest(&bytes[..65_536]))).unwrap_err();
    assert!(matches!(denied, yichen_interconnect::binary_data::BinaryDataError::Unauthorized
        | yichen_interconnect::binary_data::BinaryDataError::Revoked), "the current revoked device cannot read or write a new range: {denied:?}");
    assert!(!files.join("must-not-be-published.bin").exists());
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let durable = journal.canonical_task(&ready.identity).unwrap().unwrap();
    assert_eq!(durable.progress.state, UnifiedTransferState::Completed);
    assert_eq!(durable.receipt, Some(committed_receipt), "device revocation does not erase an already committed receipt");
    assert_eq!(fs::read(files.join("received.bin")).unwrap(), bytes);
    assert_eq!(fs::read_dir(&files).unwrap().filter_map(Result::ok).filter(|entry| entry.file_name()=="received.bin").count(), 1);
    println!("same-listener control Query during open H2 actual_ms={control_ms:?}; not a saturation/performance acceptance");
    drop(binary);
    drop(io);
}
