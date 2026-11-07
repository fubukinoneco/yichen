use super::*;
use yichen_contracts::{RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, RemoteRequestEffect,
    TransferActor, TransferCommitReceipt, TransferCommitStatus, TransferDirection, TransferManagementRequest as Action,
    TransferManagementResponse as Response, TransferObjectRef, TransferTaskCategory, TransferTaskStatus,
    TransferVerifiedRangesPage, UnifiedTransferIdentity, UnifiedTransferState, VerifiedTransferChunk,
    REMOTE_AUTH_SESSION_SCHEMA_VERSION, TRANSFER_MANAGEMENT_OPERATION, transfer_operation_wire_key};

fn session() -> RemoteAuthenticatedSession {
    let session = RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
        session_id: "1".repeat(32), kind: RemoteAuthenticatedSessionKind::ServerMember,
        server_id: Some("2".repeat(32)), workspace_id: "3".repeat(32), person_id: "4".repeat(64),
        device_id: "5".repeat(32), member_id: Some("6".repeat(32)), granted_capabilities: vec!["workspace.read".into()],
        policy_generation: 1, created_at_unix_ms: 1, idle_expires_at_unix_ms: 60_000, expires_at_unix_ms: 60_000 };
    session.validate().unwrap();
    session
}

fn identity() -> UnifiedTransferIdentity {
    UnifiedTransferIdentity { protocol_version: 1, source_id: "3".repeat(32), transfer_id: "7".repeat(32),
        idempotency_key: "8".repeat(64) }
}

fn task() -> TransferTaskStatus {
    TransferTaskStatus { identity: identity(), category: TransferTaskCategory::File, direction: TransferDirection::Download,
        state: UnifiedTransferState::Transferring, total_bytes: 20, verified_bytes: 10, sent_bytes: 10,
        accepted_sequence: 1, revision: 2, display_name: None, owner: None, can_cancel: true, error: None }
}

fn check(result: &Response, action: &Action) -> Result<(), &'static str> {
    let session = session();
    validate_transfer_response(result, action, &session, &session.device_id, 10)
}

fn userdata_preparation(operation: yichen_contracts::ComponentUserDataDownloadOperation,
    total_bytes: u64) -> (Action, Response) {
    use yichen_contracts::{AuthenticatedTransferContext, ComponentUserDataPreparation,
        RemoteRegistrationSecret, TransferChecksumAlgorithm, TransferEnqueueRequest,
        TransferReceiverIntent, TransferResourceRequest, TransferTaskBinding, TransferTaskTicket,
        UnifiedTransferDescriptor};
    let session = session();
    let destination = TransferObjectRef { domain: "system.local_file_manager".into(),
        object_id: "held-private-result".into(), version: "native-entity".into(), binding_generation: 1 };
    let request = TransferEnqueueRequest { operation_id: identity().idempotency_key,
        resource: TransferResourceRequest::ComponentUserDataDownload {
            component_id: "yichen.reader".into(), instance_id: "temporary-instance".into(),
            client_session_id: "original-nonce".into(), relative_path: "saved.json".into(), operation,
            receiver: TransferReceiverIntent { preparation_id: "held-receiver".into(),
                device_id: session.device_id.clone(), storage_owner: session.person_id.clone(),
                destination: destination.clone() } }, chunk_bytes: 32 * 1024 };
    let mut status = task();
    status.total_bytes = total_bytes; status.sent_bytes = 0; status.verified_bytes = 0;
    let preparation = ComponentUserDataPreparation::Ready {
        binding: TransferTaskBinding { descriptor: UnifiedTransferDescriptor { identity: identity(),
            direction: TransferDirection::Download, source: TransferObjectRef {
                domain: yichen_contracts::COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(),
                object_id: "immutable-captured-source".into(), version: "a".repeat(64), binding_generation: 4 },
            sink: destination, total_bytes, chunk_bytes: request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some("a".repeat(64)) },
            context: AuthenticatedTransferContext { source_id: session.workspace_id,
                actor: TransferActor::ServerMember { member_id: session.member_id.unwrap(), device_id: session.device_id },
                session_binding: session.session_id, connection_epoch: 1 }, expires_at_unix_ms: 2_000 },
        ticket: TransferTaskTicket { ticket_id: "owned-userdata-ticket".into(),
            bearer: RemoteRegistrationSecret::new("b".repeat(64)).unwrap(), expires_at_unix_ms: 1_000 },
        task: status, request_fingerprint: request.fingerprint().unwrap(), prepared_fingerprint: "c".repeat(64) };
    (Action::Enqueue { request }, Response::ComponentUserDataPrepared { preparation })
}

#[test]
fn userdata_ready_freezes_real_finite_descriptor_and_original_wire_authority() {
    use yichen_contracts::{ComponentUserDataDownloadOperation as Operation, ComponentUserDataPreparation};
    for (operation, size) in [(Operation::Read, 0), (Operation::Read, 245_760),
        (Operation::List, yichen_contracts::COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES)] {
        let (action, ready) = userdata_preparation(operation, size);
        assert!(check(&ready, &action).is_ok());
        assert_eq!(decode_transfer_response(serde_json::to_value(&ready).unwrap(), &action,
            &session(), &session().device_id, 10).unwrap(), ready);
        let Response::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Ready {
            binding, ticket, task, request_fingerprint, prepared_fingerprint } } = ready else { unreachable!() };
        for mutation in 0..7 {
            let mut binding = binding.clone();
            let mut ticket = ticket.clone();
            let mut task = task.clone();
            match mutation {
                0 => binding.context.actor = TransferActor::ServerMember { member_id: "9".repeat(32), device_id: session().device_id },
                1 => binding.context.actor = TransferActor::ServerMember { member_id: session().member_id.unwrap(), device_id: "9".repeat(32) },
                2 => { binding.descriptor.identity.source_id = "9".repeat(32); binding.context.source_id = "9".repeat(32);
                    task.identity.source_id = "9".repeat(32); }
                3 => binding.context.session_binding = "9".repeat(32),
                4 => ticket.expires_at_unix_ms = 10,
                5 => ticket.expires_at_unix_ms = binding.expires_at_unix_ms + 1,
                6 => binding.descriptor.source.domain = "component.file_asset".into(),
                _ => unreachable!(),
            }
            let invalid = Response::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Ready {
                binding, ticket, task, request_fingerprint: request_fingerprint.clone(),
                prepared_fingerprint: prepared_fingerprint.clone() } };
            assert_eq!(check(&invalid, &action), Err("remote.response_binding_invalid"), "mutation {mutation}");
        }
    }
}

#[test]
fn userdata_missing_is_only_this_authenticated_read_and_never_a_zero_task() {
    use yichen_contracts::{ComponentUserDataDownloadOperation as Operation, ComponentUserDataPreparation};
    let (action, _) = userdata_preparation(Operation::Read, 0);
    let Action::Enqueue { request } = &action else { unreachable!() };
    let missing = Response::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Missing {
        operation_id: request.operation_id.clone(), request_fingerprint: request.fingerprint().unwrap() } };
    assert!(check(&missing, &action).is_ok());
    let session = session();
    assert_eq!(validate_transfer_response(&missing, &action, &session, &"9".repeat(32), 10),
        Err("remote.response_binding_invalid"));
    let mut other = request.clone();
    let yichen_contracts::TransferResourceRequest::ComponentUserDataDownload { relative_path, .. } = &mut other.resource
        else { unreachable!() };
    *relative_path = "different.json".into();
    assert_eq!(check(&missing, &Action::Enqueue { request: other }), Err("remote.response_binding_invalid"));
    let (listing, _) = userdata_preparation(Operation::List, 0);
    assert_eq!(check(&missing, &listing), Err("remote.response_binding_invalid"));
    assert_eq!(check(&missing, &Action::Query { identity: identity() }), Err("remote.response_binding_invalid"));
}

#[test]
fn userdata_first_enqueue_requires_preparation_but_original_bound_query_still_recovers() {
    use yichen_contracts::{ComponentUserDataDownloadOperation as Operation, ComponentUserDataPreparation};
    let (action, ready) = userdata_preparation(Operation::Read, 20);
    let Response::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Ready {
        binding, ticket, task, .. } } = ready else { unreachable!() };
    assert_eq!(check(&Response::Enqueued { binding, ticket, task: task.clone() }, &action),
        Err("remote.response_binding_invalid"));
    let bound = Response::Task { task, acceptance: None, receipt: None };
    assert_eq!(check(&bound, &action), Err("remote.response_binding_invalid"));
    assert!(check(&bound, &Action::Query { identity: identity() }).is_ok());
}

#[test]
fn userdata_ticket_recovery_preserves_original_identity_and_never_returns_missing_or_upload_ready() {
    use yichen_contracts::{ComponentUserDataDownloadOperation as Operation, ComponentUserDataPreparation};
    let (enqueue, ready) = userdata_preparation(Operation::Read, 20);
    let Action::Enqueue { request } = enqueue else { unreachable!() };
    for action in [Action::RenewTicket { identity: identity() },
        Action::Resume { identity: identity(), expected_revision: 1 }] {
        assert!(check(&ready, &action).is_ok());
        let Response::ComponentUserDataPrepared { preparation } = &ready else { unreachable!() };
        preparation.validate_for(&request).unwrap();
        let missing = Response::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Missing {
            operation_id: request.operation_id.clone(), request_fingerprint: request.fingerprint().unwrap() } };
        assert_eq!(check(&missing, &action), Err("remote.response_binding_invalid"));
        for mutation in 0..6 {
            let mut invalid = ready.clone();
            let Response::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Ready {
                binding, task, .. } } = &mut invalid else { unreachable!() };
            match mutation {
                0 => { binding.descriptor.identity.transfer_id = "9".repeat(32);
                    task.identity = binding.descriptor.identity.clone(); }
                1 => binding.context.session_binding = "9".repeat(32),
                2 => { binding.descriptor.direction = TransferDirection::Upload; task.direction = TransferDirection::Upload; },
                3 => task.state = UnifiedTransferState::Completed,
                4 => task.total_bytes += 1,
                5 => binding.context.actor = TransferActor::ServerMember {
                    member_id: session().member_id.unwrap(), device_id: "9".repeat(32) },
                _ => unreachable!(),
            }
            assert_eq!(check(&invalid, &action), Err("remote.response_binding_invalid"), "mutation {mutation}");
        }
    }
    assert_eq!(check(&ready, &Action::Query { identity: identity() }), Err("remote.response_binding_invalid"));
}

#[test]
fn component_asset_enqueue_is_an_upload_and_keeps_original_session_bindings() {
    use yichen_contracts::{AuthenticatedTransferContext, RemoteRegistrationSecret,
        TransferChecksumAlgorithm, TransferEnqueueRequest, TransferResourceRequest,
        TransferTaskBinding, TransferTaskTicket, UnifiedTransferDescriptor, TRANSFER_CHUNK_BYTES};
    let session = session();
    let source = TransferObjectRef { domain: "component.file_asset".into(), object_id: "selected".into(),
        version: "actual-entity".into(), binding_generation: 1 };
    let request = TransferEnqueueRequest { operation_id: identity().idempotency_key,
        resource: TransferResourceRequest::ComponentAssetUpload { component_id: "yichen.reader".into(),
            instance_id: "temporary-instance".into(), client_session_id: "original-nonce".into(),
            asset_id: "document".into(), display_name: "owned.txt".into(), source: source.clone(), total_bytes: 20 },
        chunk_bytes: TRANSFER_CHUNK_BYTES };
    request.validate().unwrap();
    let action = Action::Enqueue { request };
    let binding = TransferTaskBinding { descriptor: UnifiedTransferDescriptor { identity: identity(),
        direction: TransferDirection::Upload, source,
        sink: TransferObjectRef { domain: "component.file_asset".into(), object_id: "stage".into(),
            version: "held-entity".into(), binding_generation: 1 }, total_bytes: 20,
        chunk_bytes: TRANSFER_CHUNK_BYTES, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some("a".repeat(64)) },
        context: AuthenticatedTransferContext { source_id: session.workspace_id.clone(),
            actor: TransferActor::ServerMember { member_id: session.member_id.clone().unwrap(),
                device_id: session.device_id.clone() }, session_binding: session.session_id.clone(), connection_epoch: 1 },
        expires_at_unix_ms: 2_000 };
    let ticket = TransferTaskTicket { ticket_id: "owned-ticket".into(),
        bearer: RemoteRegistrationSecret::new("a".repeat(64)).unwrap(), expires_at_unix_ms: 1_000 };
    let mut status = task();
    status.direction = TransferDirection::Upload; status.can_cancel = false;
    assert!(check(&Response::Enqueued { binding: binding.clone(), ticket: ticket.clone(), task: status.clone() }, &action).is_ok());
    let mut wrong = binding.clone(); wrong.descriptor.direction = TransferDirection::Download;
    assert_eq!(check(&Response::Enqueued { binding: wrong, ticket: ticket.clone(), task: status.clone() }, &action),
        Err("remote.response_binding_invalid"));
    let mut wrong = binding; wrong.context.actor = TransferActor::ServerMember { member_id: "9".repeat(32),
        device_id: session.device_id };
    assert_eq!(check(&Response::Enqueued { binding: wrong, ticket, task: status }, &action),
        Err("remote.response_binding_invalid"));
}

#[test]
fn fixed_transfer_codecs_keep_original_action_effect_payload_and_wire_key() {
    let session = session();
    for action in [Action::Queue { after_sequence: 0, limit: 32 }, Action::Query { identity: identity() },
        Action::VerifiedRanges { identity: identity(), expected_revision: 2, after_offset: None, limit: 32 }] {
        let request = transfer_request(&session.workspace_id, &session.session_id, &action, 10).unwrap();
        assert_eq!(request.effect, RemoteRequestEffect::ReadOnly);
        assert!(request.idempotency.is_none());
        assert_eq!(request.payload, serde_json::to_value(&action).unwrap());
    }
    for action in [Action::RenewTicket { identity: identity() }, Action::Pause { identity: identity(), expected_revision: 2 },
        Action::Resume { identity: identity(), expected_revision: 2 }, Action::Cancel { identity: identity(), expected_revision: 2 },
        Action::FinishUpload { identity: identity(), expected_revision: 2 }] {
        let request = transfer_request(&session.workspace_id, &session.session_id, &action, 10).unwrap();
        assert_eq!(request.operation, TRANSFER_MANAGEMENT_OPERATION);
        assert_eq!(request.effect, RemoteRequestEffect::Mutation);
        assert_eq!(request.payload, serde_json::to_value(&action).unwrap());
        assert_eq!(request.idempotency.unwrap().key, transfer_operation_wire_key(&identity().idempotency_key).unwrap());
    }
    assert!(transfer_request(&session.workspace_id, &session.session_id, &Action::Queue { after_sequence: 0, limit: 0 }, 10).is_err());
}

#[test]
fn transfer_queue_query_and_receipt_keep_source_actor_and_cursor_bindings() {
    let action = Action::Queue { after_sequence: 0, limit: 2 };
    let queue = Response::Queue { tasks: vec![task()], next_sequence: Some(1) };
    assert!(check(&queue, &action).is_ok());
    assert_eq!(check(&queue, &Action::Query { identity: identity() }), Err("remote.response_binding_invalid"));
    let mut other = task(); other.identity.source_id = "9".repeat(32);
    assert_eq!(check(&Response::Queue { tasks: vec![other], next_sequence: Some(1) }, &action), Err("remote.response_binding_invalid"));
    assert_eq!(check(&Response::Queue { tasks: vec![task(), task()], next_sequence: Some(1) }, &action), Err("remote.response_binding_invalid"));
    let session = session();
    let receipt = TransferCommitReceipt { identity: identity(), status: TransferCommitStatus::Committed,
        object: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "object".into(), version: "version".into(), binding_generation: 1 },
        storage_owner: "4".repeat(64), actor: TransferActor::ServerMember { member_id: session.member_id.clone().unwrap(), device_id: session.device_id.clone() },
        size_bytes: 20, sha256: "a".repeat(64), receipt_id: "receipt".into() };
    receipt.validate().unwrap();
    let response = Response::Task { task: task(), acceptance: None, receipt: Some(receipt.clone()) };
    assert!(check(&response, &Action::Query { identity: identity() }).is_ok());
    let mut wrong = receipt; wrong.actor = TransferActor::ServerMember { member_id: "9".repeat(32), device_id: session.device_id.clone() };
    assert_eq!(check(&Response::Task { task: task(), acceptance: None, receipt: Some(wrong) }, &Action::Query { identity: identity() }),
        Err("remote.response_binding_invalid"));
    assert_eq!(validate_transfer_response(&response, &Action::Query { identity: identity() }, &session, &"9".repeat(32), 10),
        Err("remote.response_binding_invalid"));
}

#[test]
fn verified_range_decoder_preserves_exact_revision_and_advancing_page() {
    let action = Action::VerifiedRanges { identity: identity(), expected_revision: 2, after_offset: Some(0), limit: 1 };
    let page = TransferVerifiedRangesPage { identity: identity(), revision: 2,
        chunks: vec![VerifiedTransferChunk { offset: 10, length: 10, sha256: "a".repeat(64) }], next_after_offset: Some(10) };
    let response = Response::VerifiedRanges { page: page.clone() };
    assert!(check(&response, &action).is_ok());
    assert_eq!(decode_transfer_response(serde_json::to_value(&response).unwrap(), &action, &session(), &session().device_id, 10).unwrap(), response);
    let mut wrong = page.clone(); wrong.revision = 3;
    assert_eq!(check(&Response::VerifiedRanges { page: wrong }, &action), Err("remote.response_binding_invalid"));
    let mut wrong = page; wrong.chunks[0].offset = 0; wrong.next_after_offset = Some(0);
    assert!(check(&Response::VerifiedRanges { page: wrong }, &action).is_err());
}

#[test]
fn extracted_transfer_mutation_failure_contract_does_not_retry_or_change_read_errors() {
    for code in ["remote.request_send_failed", "remote.response_receive_failed", "remote.response_invalid", "remote.response_binding_invalid"] {
        assert_eq!(transfer_mutation_result::<()>(Err(code), RemoteRequestEffect::Mutation), Err("remote.mutation_effect_uncertain"));
        assert_eq!(transfer_mutation_result::<()>(Err(code), RemoteRequestEffect::ReadOnly), Err(code));
    }
    assert_eq!(transfer_mutation_result::<()>(Err("transfer.denied"), RemoteRequestEffect::Mutation), Err("transfer.denied"));
}

#[test]
fn public_transfer_view_requires_original_terminal_receipt_and_strips_native_binding() {
    let session = session();
    let mut completed = task(); completed.state = UnifiedTransferState::Completed; completed.verified_bytes = completed.total_bytes;
    assert!(transfer_task_view(&session.workspace_id, Response::Task { task: completed.clone(), acceptance: None, receipt: None }).is_err());
    let receipt = TransferCommitReceipt { identity: identity(), status: TransferCommitStatus::Committed,
        object: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "native-object".into(), version: "version".into(), binding_generation: 1 },
        storage_owner: "4".repeat(64), actor: TransferActor::ServerMember { member_id: session.member_id.clone().unwrap(), device_id: session.device_id },
        size_bytes: 20, sha256: "a".repeat(64), receipt_id: "native-receipt".into() };
    let view = transfer_task_view(&session.workspace_id, Response::Task { task: completed, acceptance: None, receipt: Some(receipt) }).unwrap();
    let wire = serde_json::to_value(view).unwrap();
    assert_eq!(wire["receipt"], serde_json::json!({ "size_bytes":20, "sha256":"a".repeat(64) }));
    assert!(wire.get("binding").is_none());
    assert!(wire.get("ticket").is_none());
    assert!(!wire.to_string().contains("native-object"));
}
