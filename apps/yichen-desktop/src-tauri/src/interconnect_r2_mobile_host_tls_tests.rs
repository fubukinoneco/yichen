use super::*;
use serde_json::json;
use yichen_contracts::{
    CONVERSATION_GUEST_AI_ACK_ACTION, CONVERSATION_GUEST_AI_PULL_ACTION,
    CONVERSATION_GUEST_AI_REGISTER_ACTION, CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
    CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION, CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
    CONVERSATION_GUEST_MEDIA_SOURCE_ACTION, ConversationContentV1,
    ConversationGuestMediaCapabilitiesV1, ConversationGuestMediaSourceV1, MobileDiagnosticDigestKind,
    MobileServerMemberOperation as Operation, ServerConversationGuestAiPullResult,
    ServerConversationGuestAiRegisterResult, ServerConversationMessageSendResult,
    mobile_server_guest_operation,
};
use yichen_interconnect::{ControlLane, RemoteControlKey, RemoteControlPool};
use yichen_interconnect::client::{self, ClientError};

fn key(session: &RemoteAuthenticatedSession) -> RemoteControlKey {
    RemoteControlKey {
        source_id: session.workspace_id.clone(), principal_id: session.member_id.clone().unwrap(),
        device_id: session.device_id.clone(), identity_epoch: "round2-synthetic-owner-epoch".into(),
        session_binding_digest: yichen_contracts::mobile_server_member_diagnostic_digest(
            MobileDiagnosticDigestKind::Session, &session.session_id), lane: ControlLane::Control,
    }
}

fn invocation(session: &RemoteAuthenticatedSession, operation: Operation, arguments: Value,
    mutation_id: Option<String>) -> WorkspaceRemoteCapabilityInvokeRequest {
    let spec = operation.spec();
    WorkspaceRemoteCapabilityInvokeRequest { workspace_id: session.workspace_id.clone(),
        content_id: spec.content_id.into(), action: spec.action.into(), effect: spec.effect,
        idempotency_key: mutation_id, arguments }
}

fn pooled(pool: &RemoteControlPool, session: &RemoteAuthenticatedSession,
    pinned: &PinnedServerCertificate, addresses: &[String], request: &RemoteRequestEnvelope<Value>)
    -> Result<Value, ClientError> {
    let mut lease = pool.checkout(key(session), pinned, addresses).expect("one finite production pool lease");
    let wire = client::exchange_raw(&mut lease, &RemoteWireRequest::Session { request: Box::new(request.clone()) },
        &ipc::random_hex(16).unwrap())?;
    let result = client::session_response(request, wire);
    if result.is_ok() { lease.finish_success(); }
    result
}

fn capability(pool: &RemoteControlPool, session: &RemoteAuthenticatedSession,
    pinned: &PinnedServerCertificate, addresses: &[String], operation: Operation,
    arguments: Value, mutation_id: Option<String>) -> Result<Value, ClientError> {
    let invocation = invocation(session, operation, arguments, mutation_id);
    invoke(pool, session, pinned, addresses, &invocation, operation.spec().required_capability)
}

fn invoke(pool: &RemoteControlPool, session: &RemoteAuthenticatedSession,
    pinned: &PinnedServerCertificate, addresses: &[String], invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    required: &str) -> Result<Value, ClientError> {
    let request = client::capability_request(invocation, session, required, ipc::unix_time_ms().unwrap())?;
    let value = pooled(pool, session, pinned, addresses, &request)?;
    let result: WorkspaceRemoteCapabilityInvokeResult = serde_json::from_value(value).unwrap();
    result.validate().unwrap();
    assert_eq!(result.content_id, invocation.content_id);
    assert_eq!(result.action, invocation.action);
    Ok(result.data)
}

fn exercise_mobile_guest_relay(pool: &RemoteControlPool, session: &RemoteAuthenticatedSession,
    readonly: &RemoteAuthenticatedSession, pinned: &PinnedServerCertificate, addresses: &[String]) {
    let call = |session: &RemoteAuthenticatedSession, action, arguments, idempotency_key| {
        let spec = mobile_server_guest_operation(action).unwrap();
        let request = WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: session.workspace_id.clone(), content_id: spec.content_id.into(),
            action: spec.action.into(), effect: spec.effect, arguments, idempotency_key,
        };
        invoke(pool, session, pinned, addresses, &request, spec.required_capability)
    };
    let probe = call(readonly, CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION, json!({}), None).unwrap();
    let caps: ConversationGuestMediaCapabilitiesV1 = serde_json::from_value(probe["capabilities"].clone()).unwrap();
    caps.validate().unwrap();
    let source = ipc::random_hex(16).unwrap();
    let pull = json!({"source_workspace_id":source});
    assert_eq!(call(session, CONVERSATION_GUEST_AI_PULL_ACTION, pull.clone(), None)
        .unwrap_err().code(), "remote.capability_forbidden", "a Human session alone cannot pull guest events");

    let enable_id = ipc::random_hex(16).unwrap();
    let mut register = WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: session.workspace_id.clone(), content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
        action: CONVERSATION_GUEST_AI_REGISTER_ACTION.into(), effect: RemoteRequestEffect::Mutation,
        idempotency_key: Some(enable_id.clone()), arguments: json!({"mutation_id":enable_id,
            "source_workspace_id":source,"display_name":"Round 2 Phone Beichen","avatar_data_url":null,"enabled":true}),
    };
    // The client-side read check is deliberately insufficient here; the real Host still requires write.
    assert_eq!(invoke(pool, readonly, pinned, addresses, &register, "conversation.read")
        .unwrap_err().code(), "remote.capability_forbidden");
    let mut wrong_effect = register.clone();
    wrong_effect.effect = RemoteRequestEffect::ReadOnly;
    wrong_effect.idempotency_key = None;
    assert_eq!(invoke(pool, readonly, pinned, addresses, &wrong_effect, "conversation.read")
        .unwrap_err().code(), "remote.capability_effect_mismatch");

    let enabled: ServerConversationGuestAiRegisterResult = serde_json::from_value(
        invoke(pool, session, pinned, addresses, &register, "conversation.write").unwrap()).unwrap();
    enabled.validate().unwrap();
    assert!(enabled.actor.enabled);
    assert_eq!(enabled.actor.source_workspace_id, source);
    assert_eq!(Some(enabled.actor.owner_member_id.as_str()), session.member_id.as_deref());
    let actor = enabled.actor.actor_id;
    assert_ne!(Some(actor.as_str()), session.member_id.as_deref());

    let send_id = ipc::random_hex(16).unwrap();
    let sent = capability(pool, session, pinned, addresses, Operation::Send, json!({"mutation_id":send_id,
        "target":{"kind":"direct_member","member_id":actor},"body_text":"Synthetic mobile relay question",
        "reply_to_message_id":null}), Some(send_id)).unwrap();
    let sent: ServerConversationMessageSendResult = serde_json::from_value(sent["result"].clone()).unwrap();
    let incoming: ServerConversationGuestAiPullResult = serde_json::from_value(
        call(session, CONVERSATION_GUEST_AI_PULL_ACTION, pull.clone(), None).unwrap()).unwrap();
    incoming.validate().unwrap();
    assert_eq!(incoming.actor_id, actor);
    assert_eq!(incoming.watermark, enabled.watermark);
    assert_eq!(incoming.deliveries.len(), 1);
    assert_eq!(incoming.deliveries[0].message, sent.message);
    let thread = &sent.message.thread_id;
    let sequence = sent.message.workspace_event_sequence;
    let source_request = json!({"version":1,"source_workspace_id":source,"actor_id":actor,
        "conversation_id":thread,"message_id":sent.message.message_id,"workspace_event_sequence":sequence});
    let event: ConversationGuestMediaSourceV1 = serde_json::from_value(
        call(session, CONVERSATION_GUEST_MEDIA_SOURCE_ACTION, source_request.clone(), None).unwrap()).unwrap();
    event.validate().unwrap();
    assert_eq!(serde_json::to_value(&event.request).unwrap(), source_request);
    assert_eq!(event.content.legacy_body(), sent.message.body_text);
    let mut wrong_sequence = source_request;
    wrong_sequence["workspace_event_sequence"] = json!(sequence + 1);
    assert_eq!(call(session, CONVERSATION_GUEST_MEDIA_SOURCE_ACTION, wrong_sequence, None)
        .unwrap_err().code(), "remote.capability_forbidden");

    let body = "Synthetic mobile relay answer";
    let content = ConversationContentV1::from_legacy_text(&ipc::random_hex(16).unwrap(), body);
    let publication = "round2:phone-reply:1";
    let rejected_id = ipc::random_hex(16).unwrap();
    let mut publish = json!({"version":1,"mutation_id":rejected_id,"source_workspace_id":source,
        "actor_id":actor,"conversation_id":thread,"publication_id":publication,"text":body,"content":content});
    assert_eq!(call(session, CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION, publish.clone(), Some(rejected_id))
        .unwrap_err().code(), "remote.capability_forbidden", "pull does not authorize publishing before ACK");
    let ack_id = ipc::random_hex(16).unwrap();
    let ack = call(session, CONVERSATION_GUEST_AI_ACK_ACTION, json!({"mutation_id":ack_id,
        "source_workspace_id":source,"actor_id":actor,"sequence":sequence}), Some(ack_id)).unwrap();
    assert_eq!(ack, json!({"actor_id":actor,"watermark":sequence}));

    let disable_id = ipc::random_hex(16).unwrap();
    register.arguments["mutation_id"] = json!(disable_id);
    register.arguments["enabled"] = json!(false);
    register.idempotency_key = Some(disable_id);
    let disabled = invoke(pool, session, pinned, addresses, &register, "conversation.write").unwrap();
    assert_eq!(disabled["actor"]["actor_id"], actor);
    assert_eq!(disabled["actor"]["enabled"], false);
    assert_eq!(call(session, CONVERSATION_GUEST_AI_PULL_ACTION, pull, None)
        .unwrap_err().code(), "remote.capability_forbidden");
    let receipt = json!({"version":1,"source_workspace_id":source,"actor_id":actor,
        "conversation_id":thread,"publication_id":publication,"content_sha256":content.fingerprint().unwrap()});
    assert_eq!(call(readonly, CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION, receipt.clone(), None).unwrap(),
        json!({"receipt":null}));

    let publish_id = ipc::random_hex(16).unwrap();
    publish["mutation_id"] = json!(publish_id);
    let posted = call(session, CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION, publish, Some(publish_id)).unwrap();
    assert_eq!(call(readonly, CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION, receipt.clone(), None).unwrap(),
        json!({"receipt":posted}));
    let mut wrong_digest = receipt;
    wrong_digest["content_sha256"] = json!("0".repeat(64));
    assert_eq!(call(readonly, CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION, wrong_digest, None)
        .unwrap_err().code(), "remote.idempotency_conflict");
    let history = capability(pool, readonly, pinned, addresses, Operation::Messages,
        json!({"thread_id":thread,"limit":20}), None).unwrap();
    let mut committed = history["message_page"]["messages"].as_array().unwrap().iter()
        .filter(|message| message["message_id"] == posted["message_id"]);
    let message = committed.next().unwrap();
    assert_eq!(message["author_member_id"], actor);
    assert_eq!(message["body_text"], body);
    assert!(committed.next().is_none());

    for (content_id, action, arguments) in [
        (SERVER_CONVERSATION_CONTENT_ID, "conversation.group_manage_list", json!({})),
        ("server.pixel_room", "pixel_room.world_read", json!({})),
    ] {
        let request = WorkspaceRemoteCapabilityInvokeRequest {workspace_id: session.workspace_id.clone(),
            content_id: content_id.into(), action: action.into(), effect: RemoteRequestEffect::ReadOnly,
            arguments, idempotency_key: None};
        assert_eq!(invoke(pool, session, pinned, addresses, &request, "conversation.read")
            .unwrap_err().code(), "remote.capability_forbidden", "{action}");
    }
    for action in ["conversation.guest_ai_publish", "conversation.guest_ai_status", "conversation.group_dissolve"] {
        let request = WorkspaceRemoteCapabilityInvokeRequest {workspace_id: session.workspace_id.clone(),
            content_id: SERVER_CONVERSATION_CONTENT_ID.into(), action: action.into(), effect: RemoteRequestEffect::Mutation,
            arguments: json!({}), idempotency_key: Some(ipc::random_hex(16).unwrap())};
        assert_eq!(invoke(pool, session, pinned, addresses, &request, "conversation.write")
            .unwrap_err().code(), "remote.capability_forbidden", "{action}");
    }
}

fn reauthenticate(host: &MutualServerHost, identity: &UnlockedFormalIdentity, device: &RegisteredDevice,
    previous: &MutualJoin, requested_capabilities: Vec<String>) -> MutualJoin {
    let started = Instant::now();
    let authentication = &previous.authentication;
    let grant = &previous.retained_account_grant;
    grant.validate().unwrap();
    assert!(grant.expires_at_unix_ms > ipc::unix_time_ms().unwrap());
    let authorization = authentication.member_card.as_ref().unwrap().claims.account_authorization.as_ref().unwrap();
    assert!(authorization.grant_id == grant.grant_id, "retained credential must match the authenticated card binding");
    assert_eq!(authorization.credential_generation, grant.credential_generation);
    let pinned = verify_server_license(&host.initialized.license, ipc::unix_time_ms().unwrap()).unwrap();
    let mut connection = RemoteTlsClient::new(&pinned, RemoteTransportTimeouts::default()).unwrap()
        .connect_candidates(&host.initialized.license.claims.candidate_addresses).unwrap();
    let hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT,
        trace: TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap()).unwrap(),
        handshake_id: ipc::random_hex(16).unwrap(), target_workspace_id: authentication.session.workspace_id.clone(),
        person_id: identity.identity().person_id().as_str().into(), device_id: device.license().device_id().as_str().into(),
        intent: RemoteHandshakeIntent::MemberAuthentication, requested_capabilities,
        client_nonce: ipc::random_hex(32).unwrap(), client_time_unix_ms: ipc::unix_time_ms().unwrap(),
    };
    let RemoteWireResponse::Challenge { challenge } = exchange(&mut connection,
        RemoteWireRequest::AuthenticationBegin { hello: Box::new(hello.clone()) }).unwrap() else {
        panic!("normal reauthentication challenge");
    };
    let proof = create_device_challenge_proof(&hello, &challenge, device, ipc::unix_time_ms().unwrap()).unwrap();
    let RemoteWireResponse::AuthenticationResult { result } = exchange(&mut connection,
        RemoteWireRequest::AuthenticationComplete { completion: Box::new(RemoteAuthenticationComplete {
            hello, challenge: *challenge, proof,
            device_license_base64: Base64UrlUnpadded::encode_string(&device.license().to_bytes().unwrap()),
            member_card: authentication.member_card.clone(), join_password: None, personal_trust: None,
            account_auth: Some(account_wire_refresh_for_test(grant)),
        }) }).unwrap() else { panic!("normal same-member reauthentication"); };
    assert_eq!(result.session.member_id, authentication.session.member_id);
    let retained_account_grant = result.account_grant.as_ref().unwrap_or(grant).clone();
    MutualJoin { connection, authentication: *result, retained_account_grant, timing: MutualJoinTiming {
        policy_ms: 0, registration_ms: 0, authentication_ms: started.elapsed().as_millis() } }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; real 15-second Host wire idle"]
fn round2_mobile_host_real_tls_idle_receipt_and_permission_boundaries() {
    let started = Instant::now();
    let postgres_runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PostgreSQL runtime"))
        .canonicalize().unwrap();
    let root = std::env::temp_dir().join(format!("yichen-round2-mobile-host-{}-{}", std::process::id(),
        REAL_LISTENER_TEST_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed)));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let credential = BootstrapCredential::from_secret("r".repeat(64)).unwrap();
    let cluster = root.join("cluster");
    PostgresClusterInitializer::new(&postgres_runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&postgres_runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let catalog = manager.database_catalog().unwrap();
    let secrets = MemorySecretStore::default();
    let now = ipc::unix_time_ms().unwrap();
    let (owner, owner_device) = create_mutual_test_identity(&root, &secrets,
        "r2-owner", "Round 2 owner", "Round 2 desktop", DeviceType::Desktop, now - 6_000);
    let (phone, phone_device) = create_mutual_test_identity(&root, &secrets,
        "r2-phone", "Round 2 phone", "Round 2 phone", DeviceType::Phone, now - 5_000);
    let server_port = available_loopback_port();
    let mut personal_port = available_loopback_port();
    while personal_port == server_port { personal_port = available_loopback_port(); }
    let host = provision_mutual_server(&root.join("server"), &catalog, &secrets,
        &owner, &owner_device, Ipv4Addr::LOCALHOST, server_port, personal_port, now - 4_000);
    let requested = yichen_contracts::mobile_server_member_capabilities();
    let mut legacy_requested = requested.clone();
    legacy_requested.retain(|value| value != "conversation.presence");
    let mut legacy = join_mutual_server_with_capabilities(&host, &owner, &owner_device,
        &phone, &phone_device, "Round 2 phone", Ipv4Addr::LOCALHOST, legacy_requested.clone());
    assert!(!legacy.authentication.session.granted_capabilities.iter().any(|value| value == "conversation.presence"));
    assert!(legacy.authentication.session.granted_capabilities.iter().all(|value| legacy_requested.contains(value)));
    let pinned = verify_server_license(&host.initialized.license, ipc::unix_time_ms().unwrap()).unwrap();
    let addresses = &host.initialized.license.claims.candidate_addresses;
    let pool = RemoteControlPool::default();
    let presence_id = ipc::random_hex(16).unwrap();
    let presence = invocation(&legacy.authentication.session, Operation::Presence,
        serde_json::json!({"mutation_id":presence_id,"presence":null}), Some(presence_id.clone()));
    assert_eq!(client::capability_request(&presence, &legacy.authentication.session,
        "conversation.presence", ipc::unix_time_ms().unwrap()).unwrap_err(), "remote.capability_forbidden");
    // Recreate the old wrong local write check; the production Host still denies it.
    let wrong_local_check = client::capability_request(&presence, &legacy.authentication.session,
        "conversation.write", ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(pooled(&pool, &legacy.authentication.session, &pinned, addresses, &wrong_local_check)
        .unwrap_err().code(), "remote.capability_forbidden");

    let mut active = reauthenticate(&host, &phone, &phone_device, &legacy, requested.clone());
    let session = &active.authentication.session;
    assert!(session.granted_capabilities.iter().all(|value| requested.contains(value)));
    assert!(session.granted_capabilities.iter().any(|value| value == "conversation.presence"));
    capability(&pool, session, &pinned, addresses, Operation::Presence,
        serde_json::json!({"mutation_id":presence_id,"presence":null}), Some(presence_id)).unwrap();
    capability(&pool, session, &pinned, addresses, Operation::Directory,
        serde_json::json!({"limit":10}), None).unwrap();
    let keepalive = client::keepalive_request(session, ipc::unix_time_ms().unwrap()).unwrap();
    let ack = pooled(&pool, session, &pinned, addresses, &keepalive).unwrap();
    assert_eq!(ack["workspace_id"], session.workspace_id);
    assert_eq!(ack["member_id"], session.member_id.as_deref().unwrap());

    let group_id = ipc::random_hex(16).unwrap();
    let group = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: session.workspace_id.clone(),
        content_id: SERVER_CONVERSATION_CONTENT_ID.into(), action: "conversation.group_create".into(),
        effect: RemoteRequestEffect::Mutation, idempotency_key: Some(group_id.clone()),
        arguments: serde_json::json!({"mutation_id":group_id,"display_name":"must not create","member_ids":[]}) };
    let group_request = client::capability_request(&group, session, "conversation.write", ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(pooled(&pool, session, &pinned, addresses, &group_request).unwrap_err().code(), "remote.capability_forbidden");

    // Leave both an original raw socket and a successful cached lease beyond
    // the unmodified production Host's 15-second receive-idle boundary.
    capability(&pool, session, &pinned, addresses, Operation::Roster, serde_json::json!({"limit":10}), None).unwrap();
    thread::sleep(Duration::from_secs(17));
    assert!(active.connection.receive::<RemoteWireResponseEnvelope>().is_err(), "the original raw TLS socket was closed by Host idle");
    capability(&pool, session, &pinned, addresses, Operation::Roster, serde_json::json!({"limit":10}), None).unwrap();
    let idle_elapsed = started.elapsed();

    let mutation_id = ipc::random_hex(16).unwrap();
    let send = invocation(session, Operation::Send, serde_json::json!({"mutation_id":mutation_id,
        "target":{"kind":"public_room"},"body_text":"round2 controlled lost response","reply_to_message_id":null}), Some(mutation_id.clone()));
    let original = client::capability_request(&send, session, "conversation.write", ipc::unix_time_ms().unwrap()).unwrap();
    let fingerprint = original.idempotency.as_ref().unwrap().request_fingerprint.clone();
    let mut lost = pool.checkout(key(session), &pinned, addresses).unwrap();
    lost.send(&RemoteWireRequestEnvelope { schema_version: REMOTE_WIRE_SCHEMA_VERSION,
        message_id: ipc::random_hex(16).unwrap(), request: RemoteWireRequest::Session { request: Box::new(original) } }).unwrap();
    // Never receive/confirm/replay that mutation. Its only recovery is the exact read-only receipt.
    let mut readonly = reauthenticate(&host, &phone, &phone_device, &active,
        vec!["conversation.read".into(), "workspace.read".into()]);
    let read_session = &readonly.authentication.session;
    assert!(!read_session.granted_capabilities.iter().any(|value| value == "conversation.write"));
    let receipt_deadline = Instant::now() + Duration::from_secs(3);
    let receipt = loop {
        let value = capability(&pool, read_session, &pinned, addresses, Operation::Receipt,
            serde_json::json!({"mutation_id":mutation_id,"request_fingerprint":fingerprint}), None).unwrap();
        let receipt: yichen_contracts::ServerConversationMessageReceipt = serde_json::from_value(value["receipt"].clone()).unwrap();
        receipt.validate().unwrap();
        if receipt.result.is_some() { break receipt; }
        assert!(Instant::now() < receipt_deadline, "the single dispatched mutation did not settle in the fixture budget");
        thread::sleep(Duration::from_millis(100));
    };
    drop(lost);
    assert_eq!(receipt.mutation_id, mutation_id);
    assert_eq!(receipt.request_fingerprint, fingerprint);
    let committed = receipt.result.unwrap().message;
    let history = capability(&pool, read_session, &pinned, addresses, Operation::Messages,
        serde_json::json!({"thread_id":committed.thread_id,"limit":20}), None).unwrap();
    assert_eq!(history["message_page"]["messages"].as_array().unwrap().iter()
        .filter(|message| message["message_id"] == committed.message_id).count(), 1);
    assert_eq!(client::capability_request(&send, read_session, "conversation.write", ipc::unix_time_ms().unwrap()).unwrap_err(), "remote.capability_forbidden");

    exercise_mobile_guest_relay(&pool, session, read_session, &pinned, addresses);

    let wrong_identity = yichen_interconnect::generate_tls_identity(&host.initialized.license.claims.server_id).unwrap();
    let wrong_pin = PinnedServerCertificate::new(host.initialized.license.claims.server_id.as_str(),
        wrong_identity.certificate_der().to_vec(), wrong_identity.fingerprint().clone()).unwrap();
    assert!(matches!(pool.checkout(key(read_session), &wrong_pin, addresses),
        Err(yichen_interconnect::ControlPoolError::Connect(RemoteTransportErrorKind::TlsHandshakeFailed))));
    capability(&pool, read_session, &pinned, addresses, Operation::Directory, serde_json::json!({"limit":10}), None).unwrap();
    pool.clear();
    let _ = legacy.connection.shutdown();
    let _ = readonly.connection.shutdown();
    host.runtime.stop_server_listener().unwrap();
    drop(host.context);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    fs::remove_dir_all(root).unwrap();
    println!("round2_mobile_host_tls idle_boundary_seconds=15 idle_wait_seconds=17 discarded_mutation_responses=1 lost_mutation_dispatches=1 readonly_receipt=true mobile_guest_relay=true mobile_group_denied=true missing_presence_denied=true bad_pin_denied=true idle_evidence_ms={} elapsed_ms={}",
        idle_elapsed.as_millis(), started.elapsed().as_millis());
}
