use super::*;
use yichen_contracts::{
    ConversationContentV1, ConversationFileAttachmentV1, ConversationFileRefV1,
    PdiIssuedEventSourceV3, PdiOriginV1, PdiRelayAckV3, PdiRelayActorKind, PdiRelayAiPublishV3,
    PdiRelayPullV3, PdiRelayScopeV1, ServerConversationContentMessageSendRequestV1,
    ServerConversationContentPrepareRequestV1, ServerConversationFileMessageSendRequestV1,
    conversation_file_legacy_body, pdi_relay_canonical_sha256,
};

fn principal(device: char, source: &str) -> PersonalConversationPrincipal {
    let person = "a".repeat(64);
    let device = device.to_string().repeat(32);
    let mut hash = Sha256::new();
    hash.update(b"yichen.native-device-principal.v1\0");
    hash.update(person.as_bytes());
    hash.update(b"\0");
    hash.update(device.as_bytes());
    PersonalConversationPrincipal::from_native_authority(
        PersonalConversationHostBinding::from_native_profile(
            person.clone(),
            "b".repeat(32),
            "local".into(),
            "synthetic_database".into(),
        )
        .unwrap(),
        person,
        device,
        source.into(),
        format!("{:x}", hash.finalize()),
        "f".repeat(32),
        1,
    )
    .unwrap()
}

fn publication(id: &str, issued: &PdiIssuedEventSourceV3) -> PdiRelayAiPublishV3 {
    let event = PersonalConversationEvent {
        event_id: issued.event.event_id.clone(),
        actor: PersonalConversationEventActor {
            kind: if issued.event.actor.kind == PdiRelayActorKind::User {
                "user"
            } else {
                "bot"
            }
            .into(),
            account_id: issued.event.actor.account_id.clone(),
            display_name: issued.event.actor.display_name.clone(),
        },
        conversation: PersonalConversationEventThread {
            id: issued.event.conversation.id.clone(),
            kind: issued.event.conversation.kind.clone(),
        },
        text: issued.event.text.clone(),
        timestamp_ms: issued.event.timestamp_ms,
    };
    let mut request = ai_request(id, &event);
    let (workspace, transport) = match &issued.delivery.scope {
        PdiRelayScopeV1::Personal { workspace_id } => (workspace_id, "personal"),
        PdiRelayScopeV1::Server { workspace_id, .. } => (workspace_id, "server"),
    };
    let session = format!(
        "framework:{workspace}:{}:{}",
        event.conversation.kind, event.conversation.id
    );
    request.output["target"]["target_id"] = json!(session);
    request.output["target"]["address"]["workspace_id"] = json!(workspace);
    request.output["target"]["address"]["transport"] = json!(transport);
    request.output["target"]["address"]["session_id"] = json!(session);
    request.output_sha256 = pdi_relay_canonical_sha256(&request.output).unwrap();
    PdiRelayAiPublishV3 {
        publication_id: request.publication_id,
        event_id: request.event_id,
        conversation_id: request.conversation_id,
        output: request.output,
        output_sha256: request.output_sha256,
        delivery: issued.delivery.clone(),
    }
}

fn long_publication(id: &str, issued: &PdiIssuedEventSourceV3) -> (PdiRelayAiPublishV3, String) {
    let mut request = publication(id, issued);
    let body = format!(
        "{}\n\n```yc1\n{{\"type\":\"bar\",\"values\":{{\"one\":7,\"two\":4}}}}\n```\n\n|n|v|\n|-|-|\n|1|7|\n",
        "a".repeat(3_980)
    );
    request.output["payload_parts"][0]["content"] = json!(body);
    request.output_sha256 = pdi_relay_canonical_sha256(&request.output).unwrap();
    (request, body)
}

fn assert_publication<'a>(
    parts: &yichen_server::ConversationMessageParts,
    rows: impl Iterator<Item = (&'a String, &'a String)>,
    expected: &str,
) -> String {
    assert_eq!(parts.len(), 2);
    let mut assembled = String::new();
    let group = &parts.values().next().unwrap().response_id;
    for (ordinal, (id, text)) in rows.filter(|(id, _)| parts.contains_key(*id)).enumerate() {
        let part = &parts[id];
        assert!(part.is_valid());
        assert_eq!(part.response_segment_count, 2);
        assert_eq!(part.response_ordinal as usize, ordinal);
        assert_eq!(&part.response_id, group);
        assembled.push_str(text);
    }
    assert_eq!(assembled, expected);
    group.clone()
}

#[test]
#[ignore = "requires a fresh owned PostgreSQL 17 C1-HOST fixture; never existing Data"]
fn pdi_v3_original_owner_personal_server_issued_ack_publication_and_legacy_gate() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root =
        PathBuf::from(std::env::var_os("YICHEN_PDI_V3_PG_ROOT").expect("fresh fixture root"));
    assert!(!root.exists(), "only a new synthetic root is allowed");
    std::fs::create_dir_all(&root).unwrap();
    let credential = BootstrapCredential::from_secret("c".repeat(64)).unwrap();
    let cluster = root.join("Data");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("a".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let migrations = server_migration_set().unwrap();
        let previous = MigrationSet::new(migrations.module().clone(), migrations.migrations()[..36].to_vec()).unwrap();
        catalog.apply_migrations(&target, &previous).unwrap();
        let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let mut observer = catalog.connect(&target).unwrap();
        let human = principal('c', "third-device");
        let receiver = principal('d', "recipient-source");
        let local = principal('b', "local");
        assert!(store.personal_roster_profiles(&human,&NativeFixture).unwrap().is_empty());
        assert_eq!(observer.query_one("SELECT (SELECT count(*) FROM yichen_server.conversation_scopes)
            +(SELECT count(*) FROM yichen_server.conversation_actors)+(SELECT count(*) FROM yichen_server.conversation_threads)",&[])
            .unwrap().get::<_,i64>(0),0,"roster read must not ensure any original scope, actor or thread");
        let personal = store
            .personal_initialize(&human, &NativeFixture, 10)
            .unwrap();
        assert_ne!(personal.scope_id, "local");
        store
            .personal_profile_publish(
                &receiver,
                &NativeFixture,
                &profile("v3-profile", "Receiver AI"),
                11,
            )
            .unwrap();
        store
            .personal_set_accepting(&receiver, &NativeFixture, true, 12)
            .unwrap();
        let profiles=store.personal_roster_profiles(&human,&NativeFixture).unwrap();
        assert_eq!(profiles.len(),1);
        assert_eq!(profiles[0].source_device_id,receiver.device_id());
        assert_eq!(profiles[0].source_workspace_id,receiver.source_workspace_id());
        assert!(profiles[0].profile.accepting);
        store
            .personal_publish(
                &human,
                &NativeFixture,
                &publish(
                    &human,
                    &personal.public_conversation_id,
                    "legacy-input",
                    "Legacy unchanged",
                ),
                13,
            )
            .unwrap();
        let snapshot = |db: &mut Client| db.query(
            "SELECT message_id, body_text, thread_sequence FROM yichen_server.conversation_messages ORDER BY message_id",
            &[],
        ).unwrap().iter().map(|row| (row.get::<_,String>(0), row.get::<_,String>(1), row.get::<_,i64>(2))).collect::<Vec<_>>();
        let baseline = snapshot(&mut observer);
        assert_eq!(baseline.len(), 1);
        let upgrade = catalog.apply_migrations(&target, &migrations).unwrap();
        assert_eq!(upgrade.previous_version, 36);
        assert_eq!(upgrade.applied_versions, [37]);
        assert_eq!(snapshot(&mut observer), baseline);
        assert_eq!(observer.query_one(
            "SELECT count(*) FROM yichen_server.conversation_publication_parts", &[]
        ).unwrap().get::<_,i64>(0), 0);
        let legacy = store
            .personal_pull(&receiver, &NativeFixture, None, 40, 14)
            .unwrap();
        store
            .personal_stop_accepting(&receiver, &NativeFixture, 15)
            .unwrap();
        let scope = PdiRelayScopeV1::Personal {
            workspace_id: "local".into(),
        };
        assert_eq!(
            store
                .pdi_v3_with_legacy_settled(&receiver, &NativeFixture, &scope, None, 16, || Ok::<
                    _,
                    (),
                >(
                    ()
                ))
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::LegacySettlementRequired
        );
        assert_eq!(observer.query_one("SELECT count(*) FROM yichen_server.conversation_guest_ai_deliveries WHERE relay_version=2
            AND issued_snapshot_json IS NULL AND acknowledged_at_unix_ms IS NULL",&[]).unwrap().get::<_,i64>(0),1);
        store
            .personal_ack(
                &receiver,
                &NativeFixture,
                &[legacy.events[0].event_id.clone()],
                17,
            )
            .unwrap();
        let host = receiver.host();
        let advisory_key = pdi_relay_canonical_sha256(&json!([
            "conversation.personal.host.v1",
            host.person_id(),
            host.device_id(),
            host.source_workspace_id(),
            host.database_binding(),
        ]))
        .unwrap();
        assert_eq!(
            store
                .pdi_v3_with_legacy_settled(&receiver, &NativeFixture, &scope, None, 18, || {
                    assert!(!observer.query_one("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))",
                        &[&advisory_key]).unwrap().get::<_,bool>(0),
                        "original host advisory remains held through the final installation callback");
                    Ok::<_, ()>("installed")
                })
                .unwrap(),
            Ok("installed")
        );
        store
            .personal_set_accepting(&receiver, &NativeFixture, true, 19)
            .unwrap();
        store
            .personal_publish(
                &human,
                &NativeFixture,
                &publish(
                    &human,
                    &personal.public_conversation_id,
                    "v3-input",
                    "Proved third-device Human",
                ),
                20,
            )
            .unwrap();
        let page = store
            .pdi_v3_pull(
                &receiver,
                &NativeFixture,
                &PdiRelayPullV3 {
                    scope: scope.clone(),
                    cursor: None,
                    limit: 40,
                },
                None,
                21,
            )
            .unwrap();
        assert_eq!(page.events.len(), 1);
        let issued = &page.events[0];
        issued.validate().unwrap();
        assert_eq!(issued.event.actor.account_id, human.person_id());
        assert_ne!(issued.event.actor.account_id, human.native_principal_id());
        match &issued.event.origin {
            PdiOriginV1::Personal {
                workspace_id,
                native_author: Some(proof),
                ..
            } => {
                assert_eq!(workspace_id, "local");
                assert_eq!(proof.device_id, human.device_id());
                assert_ne!(proof.device_id, receiver.device_id());
                assert_ne!(proof.device_id, local.device_id());
            }
            _ => panic!("Personal proof is mandatory"),
        }
        assert!(
            store
                .personal_issued_event_source(&receiver, &NativeFixture, &issued.event.event_id, 22)
                .is_err()
        );
        assert!(
            store
                .personal_ack(
                    &receiver,
                    &NativeFixture,
                    &[issued.event.event_id.clone()],
                    22
                )
                .unwrap()
                .acknowledged_event_ids
                .is_empty()
        );
        let (request, personal_body) = long_publication("pdi.desktop.v2-personal", issued);
        assert!(
            store
                .pdi_v3_ai_publish(&receiver, &NativeFixture, &request, None, 22)
                .is_err()
        );
        let mut changed = issued.delivery.clone();
        changed.event_sha256 = "0".repeat(64);
        assert!(
            store
                .pdi_v3_event_source(&receiver, &NativeFixture, &changed, None, 22)
                .is_err()
        );
        store
            .pdi_v3_ack(
                &receiver,
                &NativeFixture,
                &PdiRelayAckV3 {
                    deliveries: vec![issued.delivery.clone()],
                },
                None,
                23,
            )
            .unwrap();
        store
            .personal_stop_accepting(&receiver, &NativeFixture, 24)
            .unwrap();
        assert_eq!(
            store
                .pdi_v3_event_source(&receiver, &NativeFixture, &issued.delivery, None, 25)
                .unwrap(),
            *issued
        );
        let receipt = store
            .pdi_v3_ai_publish(&receiver, &NativeFixture, &request, None, 26)
            .unwrap();
        assert_eq!(
            store
                .pdi_v3_ai_publish(&receiver, &NativeFixture, &request, None, 27)
                .unwrap(),
            receipt
        );
        assert_eq!(
            store
                .pdi_v3_ai_receipt(
                    &receiver,
                    &NativeFixture,
                    &request.publication_id,
                    &issued.delivery,
                    None,
                    28
                )
                .unwrap(),
            receipt
        );

        let history = store.personal_presentation_history(
            &human, &NativeFixture, &request.conversation_id, None, 20, 29,
        ).unwrap();
        let personal_group = assert_publication(&history.message_parts, history.messages.iter()
            .map(|row| (&row.message.message_id, &row.message.body)), &personal_body);
        let tail = store.personal_presentation_history(
            &human, &NativeFixture, &request.conversation_id, None, 1, 29,
        ).unwrap();
        assert_eq!(tail.message_parts.len(), 1);
        assert_eq!(tail.message_parts[&tail.messages[0].message.message_id].response_ordinal, 1);

        let workspace = "1".repeat(32);
        let server_store = PostgresServerStore::new(catalog.connect(&target).unwrap());
        server_store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: "2".repeat(32),
                    display_name: "Synthetic Server".into(),
                    server_public_key: "3".repeat(64),
                    tls_certificate_sha256: "4".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 30,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: local.person_id().into(),
                    identity_public_key: "6".repeat(64),
                    device_id: local.device_id().into(),
                    device_public_key: "8".repeat(64),
                    bound_at_unix_ms: 30,
                },
            )
            .unwrap();
        server_store.activate(&workspace, 31).unwrap();
        let verified = VerifiedServerRuntimeBinding {
            workspace: server_store.workspace(&workspace).unwrap(),
            owner: server_store.owner(&workspace).unwrap(),
        };
        let membership = PostgresMembershipStore::new(catalog.connect(&target).unwrap());
        let member = membership
            .read_owner_principal(&verified.owner)
            .unwrap()
            .unwrap();
        let binding = PdiConversationServerBinding::from_verified_runtime(
            &verified,
            &member,
            local.host().clone(),
        )
        .unwrap();
        let server_scope = binding.scope();
        assert_eq!(
            observer
                .query_one(
                    "SELECT count(*) FROM yichen_server.workspace_content_exports
            WHERE workspace_id=$1 AND content_id='server.conversation'",
                    &[&workspace]
                )
                .unwrap()
                .get::<_, i64>(0),
            0,
            "original member conversation is a fixed service, not an optional export row"
        );
        assert!(
            !store
                .pdi_v3_server_exposure(&local, &NativeFixture, &binding, 32)
                .unwrap()
        );
        assert!(
            !store
                .pdi_v3_scope_eligible(&receiver, &NativeFixture, &server_scope, Some(&binding), 32)
                .unwrap()
        );
        let source_profile = store
            .pdi_v3_source_profile(&receiver, &NativeFixture, 32)
            .unwrap();
        assert!(
            !store
                .pdi_v3_set_accepting(
                    &receiver,
                    &NativeFixture,
                    &server_scope,
                    Some(&binding),
                    Some(&source_profile),
                    true,
                    32
                )
                .unwrap()
                .accepting
        );
        let members_before: i64 = observer
            .query_one("SELECT count(*) FROM yichen_server.members", &[])
            .unwrap()
            .get(0);
        store
            .pdi_v3_set_server_exposure(&local, &NativeFixture, &binding, true, 33)
            .unwrap();
        assert!(
            !store
                .pdi_v3_scope_eligible(&local, &NativeFixture, &server_scope, Some(&binding), 33)
                .unwrap()
        );
        assert_eq!(
            store
                .pdi_v3_set_accepting(
                    &local,
                    &NativeFixture,
                    &server_scope,
                    Some(&binding),
                    Some(&source_profile),
                    true,
                    33
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "local Server stays on the original C1a consumer, not a second PDI actor"
        );
        assert!(
            store
                .pdi_v3_pull(
                    &local,
                    &NativeFixture,
                    &PdiRelayPullV3 {
                        scope: server_scope.clone(),
                        cursor: None,
                        limit: 40,
                    },
                    Some(&binding),
                    33
                )
                .unwrap()
                .events
                .is_empty()
        );
        assert_eq!(observer.query_one("SELECT count(*) FROM yichen_server.conversation_actors
            WHERE workspace_id=$1 AND actor_kind='ai' AND native_device_id=$2 AND native_source_workspace_id=$3",
            &[&workspace,&local.device_id(),&local.source_workspace_id()]).unwrap().get::<_,i64>(0),0);
        store
            .pdi_v3_set_accepting(
                &receiver,
                &NativeFixture,
                &server_scope,
                Some(&binding),
                Some(&source_profile),
                true,
                34,
            )
            .unwrap();
        assert!(
            store
                .pdi_v3_scope_eligible(&receiver, &NativeFixture, &server_scope, Some(&binding), 35)
                .unwrap()
        );
        let session = ServerConversationSessionRequest {
            workspace_id: workspace.clone(),
            session_id: "9".repeat(32),
            member_id: member.member_id,
            session_policy_generation: 1,
        };
        observer.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,
            policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES($1,$2,$3,$4,$5,$6,1,'active',30,30,100000,100000)",
            &[&session.session_id,&workspace,&"2".repeat(32),&session.member_id,&local.person_id(),&local.device_id()]).unwrap();
        let send = |id: char, text: &str, now| ServerConversationMessageSendRequest {
            session: session.clone(),
            mutation_id: id.to_string().repeat(32),
            target: ServerConversationMessageTarget::PublicRoom,
            reply_to_message_id: None,
            body_text: text.into(),
            created_at_unix_ms: now,
        };
        let idem = |id: char| IdempotencyContext {
            key: id.to_string().repeat(32),
            request_fingerprint: id.to_string().repeat(64),
            scope: WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION.into(),
        };
        let receiver_actor: String = observer
            .query_one(
                "SELECT actor_id FROM yichen_server.conversation_actors WHERE workspace_id=$1
            AND actor_kind='ai' AND native_device_id=$2 AND native_source_workspace_id=$3",
                &[
                    &workspace,
                    &receiver.device_id(),
                    &receiver.source_workspace_id(),
                ],
            )
            .unwrap()
            .get(0);
        let directory = store
            .directory(&yichen_contracts::ServerConversationDirectoryRequest {
                session: session.clone(),
                after_member_id: None,
                limit: 40,
                now_unix_ms: 39,
            })
            .unwrap();
        assert!(
            directory
                .members
                .iter()
                .any(|member| member.member_id == receiver_actor)
        );
        let ordinary = store
            .send_idempotent(
                &send('a', "Unproved original member", 40),
                &idem('a'),
                10000,
            )
            .unwrap()
            .0;
        let author =
            PdiConversationNativeAuthor::from_native_authority(binding.clone(), &local).unwrap();
        store
            .send_idempotent_native(
                &send('b', "Actual native creator", 41),
                &idem('b'),
                10000,
                &author,
                &NativeFixture,
            )
            .unwrap();
        observer.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.beichen_chat'",&[&workspace]).unwrap();
        let host_ai = store
            .synchronize_framework_actor(&workspace, "Host Beichen", None, 42)
            .unwrap();
        store
            .publish_framework_reply(
                &workspace,
                &ordinary.thread.thread_id,
                "host-ai-response",
                "Authenticated Host BOT",
                43,
            )
            .unwrap();
        let personal_count: i64 = observer
            .query_one(
                "SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id=$1",
                &[&personal.scope_id],
            )
            .unwrap()
            .get(0);
        let page = store
            .pdi_v3_pull(
                &receiver,
                &NativeFixture,
                &PdiRelayPullV3 {
                    scope: server_scope.clone(),
                    cursor: None,
                    limit: 40,
                },
                Some(&binding),
                44,
            )
            .unwrap();
        assert_eq!(page.events.len(), 3);
        assert_eq!(page.events[0].event.actor.account_id, session.member_id);
        assert_eq!(page.events[1].event.actor.account_id, local.person_id());
        assert_eq!(page.events[2].event.actor.kind, PdiRelayActorKind::Bot);
        assert_eq!(page.events[2].event.actor.account_id, host_ai.actor_id);
        for issued in &page.events {
            issued.validate().unwrap();
            assert_eq!(issued.delivery.scope, server_scope);
        }
        let selected = &page.events[1];
        store
            .pdi_v3_ack(
                &receiver,
                &NativeFixture,
                &PdiRelayAckV3 {
                    deliveries: page
                        .events
                        .iter()
                        .map(|issued| issued.delivery.clone())
                        .collect(),
                },
                Some(&binding),
                45,
            )
            .unwrap();
        let mut direct = send('c', "Original direct Human to native AI", 45);
        direct.target = ServerConversationMessageTarget::DirectMember {
            member_id: receiver_actor.clone(),
        };
        store
            .send_idempotent_native(&direct, &idem('c'), 10000, &author, &NativeFixture)
            .unwrap();
        let private = store
            .pdi_v3_pull(
                &receiver,
                &NativeFixture,
                &PdiRelayPullV3 {
                    scope: server_scope.clone(),
                    cursor: None,
                    limit: 40,
                },
                Some(&binding),
                45,
            )
            .unwrap();
        assert_eq!(private.events.len(), 1);
        assert_eq!(private.events[0].event.conversation.kind, "direct");
        store
            .pdi_v3_ack(
                &receiver,
                &NativeFixture,
                &PdiRelayAckV3 {
                    deliveries: vec![private.events[0].delivery.clone()],
                },
                Some(&binding),
                45,
            )
            .unwrap();
        let direct_output = publication("pdi.desktop.v2-server-direct", &private.events[0]);
        store
            .pdi_v3_ai_publish(
                &receiver,
                &NativeFixture,
                &direct_output,
                Some(&binding),
                45,
            )
            .unwrap();
        store
            .pdi_v3_set_server_exposure(&local, &NativeFixture, &binding, false, 46)
            .unwrap();
        assert!(
            !store
                .pdi_v3_scope_eligible(&receiver, &NativeFixture, &server_scope, Some(&binding), 47)
                .unwrap()
        );
        store
            .send_idempotent_native(
                &send('d', "New input while exposure is OFF", 47),
                &idem('d'),
                10000,
                &author,
                &NativeFixture,
            )
            .unwrap();
        let issued_before_off_pull: i64 = observer
            .query_one(
                "SELECT count(*) FROM yichen_server.conversation_guest_ai_deliveries",
                &[],
            )
            .unwrap()
            .get(0);
        assert!(
            store
                .pdi_v3_pull(
                    &receiver,
                    &NativeFixture,
                    &PdiRelayPullV3 {
                        scope: server_scope.clone(),
                        cursor: None,
                        limit: 40,
                    },
                    Some(&binding),
                    47
                )
                .unwrap()
                .events
                .is_empty()
        );
        assert_eq!(
            observer
                .query_one(
                    "SELECT count(*) FROM yichen_server.conversation_guest_ai_deliveries",
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            issued_before_off_pull,
            "OFF cannot issue a new delivery"
        );
        assert_eq!(
            store
                .pdi_v3_event_source(
                    &receiver,
                    &NativeFixture,
                    &selected.delivery,
                    Some(&binding),
                    48
                )
                .unwrap(),
            *selected
        );
        let (request, server_body) = long_publication("pdi.desktop.v2-server", selected);
        let receipt = store
            .pdi_v3_ai_publish(&receiver, &NativeFixture, &request, Some(&binding), 49)
            .unwrap();
        assert_eq!(
            store
                .pdi_v3_ai_receipt(
                    &receiver,
                    &NativeFixture,
                    &request.publication_id,
                    &selected.delivery,
                    Some(&binding),
                    50
                )
                .unwrap(),
            receipt
        );
        assert_eq!(observer.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id=$1",&[&personal.scope_id]).unwrap().get::<_,i64>(0),personal_count);
        assert_eq!(
            observer
                .query_one("SELECT count(*) FROM yichen_server.members", &[])
                .unwrap()
                .get::<_, i64>(0),
            members_before
        );
        let read_server = |limit| store.content_messages_with_parts(
            &yichen_contracts::ServerConversationMessagesRequest {
                session: session.clone(), thread_id: request.conversation_id.clone(),
                before_thread_sequence: None, limit, now_unix_ms: 50,
            }
        ).unwrap();
        let (history, parts) = read_server(20);
        let server_group = assert_publication(&parts, history.messages.iter()
            .map(|row| (&row.message.message_id, &row.message.body_text)), &server_body);
        assert_ne!(personal_group, server_group);
        let (tail, tail_parts) = read_server(1);
        assert_eq!(tail_parts.len(), 1);
        assert_eq!(tail_parts[&tail.messages[0].message.message_id].response_ordinal, 1);
        let mut wrong = selected.delivery.clone();
        wrong.target_source_ref.device_id = "e".repeat(32);
        assert!(
            store
                .pdi_v3_event_source(&receiver, &NativeFixture, &wrong, Some(&binding), 51)
                .is_err()
        );
        wrong = selected.delivery.clone();
        wrong.scope = PdiRelayScopeV1::Personal {
            workspace_id: personal.scope_id.clone(),
        };
        assert!(
            store
                .pdi_v3_event_source(&receiver, &NativeFixture, &wrong, None, 51)
                .is_err()
        );
        let actual_now:i64=observer.query_one("SELECT FLOOR(EXTRACT(EPOCH FROM clock_timestamp())*1000)::bigint",&[]).unwrap().get(0);
        observer.execute("UPDATE yichen_server.short_sessions SET idle_expires_at_unix_ms=$2,expires_at_unix_ms=$2 WHERE session_id=$1",
            &[&session.session_id,&(actual_now+60_000)]).unwrap();
        let roster_request=yichen_contracts::ServerConversationRosterRequest {session:session.clone(),after_actor_id:None,limit:100,now_unix_ms:1};
        let original_counts:Vec<i64>=["members","conversation_actors","conversation_threads","conversation_messages","conversation_guest_ai_deliveries"]
            .into_iter().map(|table|observer.query_one(&format!("SELECT count(*) FROM yichen_server.{table}"),&[]).unwrap().get(0)).collect();
        let owner_roster=store.roster_for_local_host(&roster_request).unwrap();
        assert_eq!(owner_roster.audience,yichen_contracts::ServerConversationRosterAudience::OwnerHistory);
        assert!(owner_roster.entries.iter().any(|entry|entry.actor_id==receiver_actor && matches!(entry.source,
            yichen_contracts::ServerConversationRosterSource::NativeSoftware {..})));
        assert!(owner_roster.entries.iter().any(|entry|entry.actor_id==host_ai.actor_id && matches!(entry.source,
            yichen_contracts::ServerConversationRosterSource::HostFramework {..})));
        let public_roster=store.roster(&roster_request).unwrap();
        assert_eq!(public_roster.audience,yichen_contracts::ServerConversationRosterAudience::CurrentProjection);
        assert!(!public_roster.entries.iter().any(|entry|entry.actor_id==receiver_actor),"OFF original native source is not a newly public row");
        let after_counts:Vec<i64>=["members","conversation_actors","conversation_threads","conversation_messages","conversation_guest_ai_deliveries"]
            .into_iter().map(|table|observer.query_one(&format!("SELECT count(*) FROM yichen_server.{table}"),&[]).unwrap().get(0)).collect();
        assert_eq!(after_counts,original_counts,"both roster audiences only read original rows");
        let mut bad_request=roster_request.clone();bad_request.session.member_id="f".repeat(32);
        assert!(store.roster(&bad_request).is_err());

        // All new-send paths share the direct resolver; accepted work recovers first.
        store.pdi_v3_set_server_exposure(&local, &NativeFixture, &binding, true, 53).unwrap();
        store.pdi_v3_set_accepting(&receiver, &NativeFixture, &server_scope, Some(&binding),
            Some(&source_profile), true, 54).unwrap();
        let direct_send = |id, body: &str, now| {
            let mut request = send(id, body, now);
            request.target = ServerConversationMessageTarget::DirectMember {
                member_id: receiver_actor.clone(),
            };
            request
        };
        let content_send = |request: ServerConversationMessageSendRequest| {
            ServerConversationContentMessageSendRequestV1 {
                version: 1,
                content: ConversationContentV1::from_legacy_text(&request.mutation_id, &request.body_text),
                request,
            }
        };
        let prepare = |id: char, now| ServerConversationContentPrepareRequestV1 {
            version: 1,
            session: session.clone(),
            mutation_id: id.to_string().repeat(32),
            target: ServerConversationMessageTarget::DirectMember {
                member_id: receiver_actor.clone(),
            },
            now_unix_ms: now,
        };
        let file_send = |id, now| {
            let files = vec![ConversationFileAttachmentV1 {
                file_ref: ConversationFileRefV1 {
                    version: 1,
                    file_id: "9".repeat(32),
                    sha256: "a".repeat(64),
                    byte_length: 0,
                    mime_type: "application/octet-stream".into(),
                },
                display_name: "synthetic-offline.txt".into(),
            }];
            ServerConversationFileMessageSendRequestV1 {
                version: 1,
                request: direct_send(id, &conversation_file_legacy_body("", &files).unwrap(), now),
                files,
            }
        };
        let accepted_content_request = content_send(direct_send('e', "Accepted content before OFF", 55));
        let accepted_content = store.send_content_idempotent_native(&accepted_content_request, &idem('e'),
            10000, &author, &NativeFixture).unwrap();
        let accepted_prepare_request = prepare('f', 55);
        let accepted_prepare = store.prepare_server_content_thread(&accepted_prepare_request).unwrap();
        assert_eq!(store.prepare_server_file_thread(&prepare('4', 55)).unwrap_err().kind(),
            ServerConversationErrorKind::FilesTargetUnsupported,
            "enabled AI targets still do not accept ordinary files");
        assert_eq!(store.send_file_idempotent_native(&file_send('4', 55), &idem('4'), 10000,
            &author, &NativeFixture).unwrap_err().kind(), ServerConversationErrorKind::FilesTargetUnsupported);
        store.pdi_v3_set_accepting(&receiver, &NativeFixture, &server_scope, Some(&binding),
            None, false, 56).unwrap();
        let business_counts = |observer: &mut Client| -> Vec<i64> {
            ["conversation_threads", "conversation_messages", "remote_capability_replays",
                "conversation_content_preparations", "conversation_message_content",
                "conversation_mutation_receipts", "conversation_media_snapshots",
                "conversation_media_uploads", "conversation_guest_ai_deliveries"]
                .into_iter().map(|table| observer.query_one(
                    &format!("SELECT count(*) FROM yichen_server.{table} WHERE workspace_id=$1"),
                    &[&workspace]).unwrap().get(0)).collect()
        };
        let before_rejections = business_counts(&mut observer);
        let rejected_text_idempotency = IdempotencyContext::new(
            "10".repeat(16), "10".repeat(32), WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
        ).unwrap();
        let rejected_text = ServerConversationMessageSendRequest {
            mutation_id: rejected_text_idempotency.key.clone(),
            ..direct_send('1', "Must remain unsent", 57)
        };
        assert_eq!(store.send_idempotent_native(&rejected_text,
            &rejected_text_idempotency, 10000, &author, &NativeFixture).unwrap_err().kind(),
            ServerConversationErrorKind::TargetOffline);
        assert_eq!(store.send_content_idempotent_native(
            &content_send(direct_send('1', "Content must remain unsent", 57)), &idem('1'),
            10000, &author, &NativeFixture).unwrap_err().kind(),
            ServerConversationErrorKind::TargetOffline);
        assert_eq!(store.send_file_idempotent_native(&file_send('9', 57), &idem('9'), 10000,
            &author, &NativeFixture).unwrap_err().kind(), ServerConversationErrorKind::TargetOffline);
        for (request, files) in [(prepare('2', 57), false), (prepare('3', 57), true)] {
            let error = if files {
                store.prepare_server_file_thread(&request).unwrap_err()
            } else {
                store.prepare_server_content_thread(&request).unwrap_err()
            };
            assert_eq!(error.kind(), ServerConversationErrorKind::TargetOffline,
                "known OFF is rejected by the original resolver before any preparation");
        }
        assert_eq!(store.send_idempotent_native(&direct, &idem('c'), 10000,
            &author, &NativeFixture).unwrap().1, yichen_contracts::IdempotencyResultOrigin::Reused);
        let recovered_content = store.send_content_idempotent_native(&accepted_content_request,
            &idem('e'), 10000, &author, &NativeFixture).unwrap();
        assert_eq!(recovered_content.0, accepted_content.0);
        assert_eq!(recovered_content.1, yichen_contracts::IdempotencyResultOrigin::Reused);
        assert_eq!(store.prepare_server_content_thread(&accepted_prepare_request).unwrap(), accepted_prepare);
        store.pdi_v3_set_server_exposure(&local, &NativeFixture, &binding, false, 58).unwrap();
        assert_eq!(store.send_idempotent_native(&direct_send('5', "Unexposed target", 59),
            &idem('5'), 10000, &author, &NativeFixture).unwrap_err().kind(),
            ServerConversationErrorKind::AccessDenied,
            "known receiver OFF must not waive the original Server exposure boundary");
        let mut unknown = direct_send('6', "Unknown target", 59);
        unknown.target = ServerConversationMessageTarget::DirectMember {
            member_id: "00000000000000000000000000000001".into(),
        };
        assert_eq!(store.send_idempotent_native(&unknown, &idem('6'), 10000,
            &author, &NativeFixture).unwrap_err().kind(), ServerConversationErrorKind::AccessDenied);
        observer.execute("UPDATE yichen_server.workspace_content_exports SET enabled=false
            WHERE workspace_id=$1 AND content_id='server.beichen_chat'", &[&workspace]).unwrap();
        let mut disabled = direct_send('7', "Disabled framework", 59);
        disabled.target = ServerConversationMessageTarget::DirectMember { member_id: host_ai.actor_id.clone() };
        assert_eq!(store.send_idempotent_native(&disabled, &idem('7'), 10000,
            &author, &NativeFixture).unwrap_err().kind(), ServerConversationErrorKind::AccessDenied,
            "disabled non-NativeSoftware targets keep the original denial");
        assert_eq!(business_counts(&mut observer), before_rejections,
            "rejection/recovery must not create threads, publications, receipts, preparations, uploads or deliveries");
        observer
            .execute(
                "UPDATE yichen_server.members SET status='suspended'
            WHERE workspace_id=$1 AND member_id=$2",
                &[&workspace, &session.member_id],
            )
            .unwrap();
        assert_eq!(store.send_idempotent_native(&direct_send('8', "Revoked sender", 59),
            &idem('8'), 10000, &author, &NativeFixture).unwrap_err().kind(),
            ServerConversationErrorKind::AccessDenied,
            "receiver classification does not waive the sender's actual membership");
        assert!(store.roster(&roster_request).is_err(),"current suspended caller cannot read either audience");
        assert_eq!(
            store
                .pdi_v3_event_source(
                    &receiver,
                    &NativeFixture,
                    &selected.delivery,
                    Some(&binding),
                    52
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "actual current creator membership revocation is different from exposure OFF"
        );
        eprintln!("c1-host source/private-scope/legacy/issued/ACK/OFF/publication/receipt passed");
    }));
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
