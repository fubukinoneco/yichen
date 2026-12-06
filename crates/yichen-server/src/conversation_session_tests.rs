use super::*;
use yichen_contracts::{
    ConversationContentPartV1, ConversationContentV1, ConversationSessionCloseRequestV1,
    ConversationSessionCreateRequestV1, ConversationSessionListRequestV1,
    ConversationSessionRenameRequestV1, ConversationSessionStateV1, ConversationSessionTargetV1,
    ServerConversationContentMessageSendRequestV1, ServerConversationMessagesRequest,
};
use yichen_postgres_runtime::MigrationSet;

fn content(text: &str) -> ConversationContentV1 {
    ConversationContentV1 {
        version: 1,
        parts: vec![ConversationContentPartV1::Text {
            part_id: "text-1".into(),
            text: text.into(),
        }],
    }
}

fn receipt(
    outcome: crate::ConversationSessionMutationOutcome,
    origin: yichen_contracts::IdempotencyResultOrigin,
) -> yichen_contracts::ConversationSessionMutationReceiptV1 {
    assert_eq!(outcome.origin, origin);
    outcome.receipt
}

#[test]
#[ignore = "requires fresh loopback PostgreSQL 17 test data"]
fn managed_sessions_preserve_authority_default_pairs_and_late_delivery() {
    use yichen_contracts::IdempotencyResultOrigin::{Executed, Reused};
    let runtime = std::path::PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("test runtime"),
    );
    let root = std::path::PathBuf::from(
        std::env::var_os("YICHEN_SESSIONS_PG_ROOT").expect("fresh owned test root"),
    );
    std::fs::create_dir(&root).expect("test root must be new");
    let cluster = root.join("Data");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    eprintln!("owned fixture: {cluster:?}, {:?}", manager.start().unwrap());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(id(1000)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let migrations = crate::server_migration_set().unwrap();
        let previous = MigrationSet::new(
            migrations.module().clone(),
            migrations.migrations()[..35].to_vec(),
        )
        .unwrap();
        catalog.apply_migrations(&target, &previous).unwrap();
        let mut observer = catalog.connect(&target).unwrap();
        let store = PostgresConversationStore::with_additional_clients(
            catalog.connect(&target).unwrap(),
            [catalog.connect(&target).unwrap()],
        );

        let native_owner = principal('b', "local");
        let workspace_id = id(2000);
        let server_id = id(2001);
        let server = crate::PostgresServerStore::new(catalog.connect(&target).unwrap());
        server
            .prepare(
                &crate::ServerWorkspaceRecord {
                    workspace_id: workspace_id.clone(),
                    server_id: server_id.clone(),
                    display_name: "Session fixture".into(),
                    server_public_key: "3".repeat(64),
                    tls_certificate_sha256: "4".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: crate::ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &crate::ServerOwnerRecord {
                    workspace_id: workspace_id.clone(),
                    person_id: native_owner.person_id().into(),
                    identity_public_key: "6".repeat(64),
                    device_id: native_owner.device_id().into(),
                    device_public_key: "8".repeat(64),
                    bound_at_unix_ms: 1,
                },
            )
            .unwrap();
        server.activate(&workspace_id, 2).unwrap();
        let sessions = crate::PostgresSessionStore::new(catalog.connect(&target).unwrap());
        let auth = sessions
            .establish_owner_local(
                &workspace_id,
                native_owner.person_id(),
                native_owner.device_id(),
                3,
            )
            .unwrap();
        let owner = ServerConversationSessionRequest {
            workspace_id: workspace_id.clone(),
            session_id: auth.session_id,
            member_id: auth.member_id,
            session_policy_generation: auth.policy_generation,
        };
        observer.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.beichen_chat'", &[&workspace_id]).unwrap();
        let ai = store
            .synchronize_framework_actor(&workspace_id, "Fixture AI", None, 4)
            .unwrap();
        assert!(ai.enabled);
        let (low, high) =
            crate::conversation::normalized_member_pair(&owner.member_id, &ai.actor_id).unwrap();
        let legacy = id(2010);
        observer.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,direct_member_low_id,direct_member_high_id,created_at_unix_ms,updated_at_unix_ms)
            VALUES($1,$2,'direct',$3,$4,5,5)", &[&legacy,&workspace_id,&low,&high]).unwrap();
        let legacy_message = store
            .publish_framework_reply(
                &workspace_id,
                &legacy,
                "existing-reply",
                "Preserved old history",
                6,
            )
            .unwrap();
        assert_eq!(
            catalog
                .apply_migrations(&target, &migrations)
                .unwrap()
                .applied_versions,
            vec![36]
        );

        let open = ConversationSessionListRequestV1 {
            state: ConversationSessionStateV1::Open,
            cursor: None,
        };
        let closed = ConversationSessionListRequestV1 {
            state: ConversationSessionStateV1::Closed,
            cursor: None,
        };
        assert!(
            store
                .server_session_list(&owner, &open, 7)
                .unwrap()
                .sessions
                .is_empty()
        );
        let create = ConversationSessionCreateRequestV1 {
            mutation_id: id(2100),
            target: ConversationSessionTargetV1::Member {
                member_id: ai.actor_id.clone(),
            },
            title: " First ".into(),
        };
        let barrier = std::sync::Barrier::new(2);
        let first = std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                barrier.wait();
                store.server_session_create(&owner, &create, 8).unwrap()
            });
            barrier.wait();
            let first = store.server_session_create(&owner, &create, 8).unwrap();
            let other = other.join().unwrap();
            assert!(matches!(
                (first.origin, other.origin),
                (Executed, Reused) | (Reused, Executed)
            ));
            assert_eq!(other.receipt, first.receipt);
            first.receipt
        });
        let mut create_other = create.clone();
        create_other.title = "Different title".into();
        assert_eq!(
            store
                .server_session_create(&owner, &create_other, 9)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::IdempotencyConflict
        );
        create_other.mutation_id = id(2101);
        let second = receipt(
            store
                .server_session_create(&owner, &create_other, 9)
                .unwrap(),
            Executed,
        );
        assert_ne!(first.session.session, second.session.session);
        assert_eq!(first.session.title, "First");
        assert_eq!(
            store
                .server_session_list(&owner, &open, 9)
                .unwrap()
                .sessions
                .len(),
            2
        );
        let first_thread = &first.session.session.conversation_id;
        let second_thread = &second.session.session.conversation_id;

        let guest = ServerConversationSessionRequest {
            workspace_id: workspace_id.clone(),
            session_id: id(2020),
            member_id: id(2021),
            session_policy_generation: owner.session_policy_generation,
        };
        let guest_person = "7".repeat(64);
        let guest_device = id(2022);
        let policy_generation = guest.session_policy_generation as i64;
        observer.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,
            group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id)
            VALUES($1,$2,$3,$4,'Other member','member','active','[]',$5,9,9,'member')",
            &[&guest.member_id,&workspace_id,&server_id,&guest_person,&policy_generation]).unwrap();
        observer.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,
            device_type,status,added_at_unix_ms) VALUES($1,$2,$3,$4,'Guest test device','desktop','allowed',9)",
            &[&workspace_id,&guest.member_id,&guest_device,&"e".repeat(64)]).unwrap();
        observer.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,
            policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES($1,$2,$3,$4,$5,$6,$7,'active',9,9,100000,100000)",
            &[&guest.session_id,&workspace_id,&server_id,&guest.member_id,&guest_person,&guest_device,&policy_generation]).unwrap();
        assert!(
            store
                .server_session_list(&guest, &open, 9)
                .unwrap()
                .sessions
                .is_empty()
        );
        assert!(
            store
                .messages(&ServerConversationMessagesRequest {
                    session: guest.clone(),
                    thread_id: first_thread.clone(),
                    before_thread_sequence: None,
                    limit: 10,
                    now_unix_ms: 9,
                })
                .is_err()
        );

        let rename = ConversationSessionRenameRequestV1 {
            mutation_id: id(2102),
            session: first.session.session.clone(),
            expected_revision: 1,
            title: "Pinned name".into(),
        };
        let mut forged = rename.clone();
        assert_eq!(
            store
                .server_session_rename(&guest, &forged, 10)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::NotFound
        );
        forged.session.source_workspace_id = id(9999);
        assert_eq!(
            store
                .server_session_rename(&owner, &forged, 10)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let renamed = receipt(
            store.server_session_rename(&owner, &rename, 10).unwrap(),
            Executed,
        );
        assert_eq!(renamed.session.revision, 2);
        assert_eq!(
            receipt(
                store.server_session_rename(&owner, &rename, 11).unwrap(),
                Reused
            ),
            renamed
        );
        forged = rename.clone();
        forged.mutation_id = id(2103);
        assert_eq!(
            store
                .server_session_rename(&owner, &forged, 11)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::SessionRevisionConflict
        );

        let mut send = ServerConversationMessageSendRequest {
            session: owner.clone(),
            mutation_id: id(2200),
            target: ServerConversationMessageTarget::DirectMember {
                member_id: ai.actor_id.clone(),
            },
            reply_to_message_id: None,
            body_text: "Default pair send".into(),
            created_at_unix_ms: 12,
        };
        let send_request = |request: &ServerConversationMessageSendRequest| {
            store.send_idempotent(
                request,
                &grant("send", &request.mutation_id, request),
                10000,
            )
        };
        assert_eq!(send_request(&send).unwrap().0.thread.thread_id, legacy);
        let history = |thread: &str| {
            store
                .messages(&ServerConversationMessagesRequest {
                    session: owner.clone(),
                    thread_id: thread.into(),
                    before_thread_sequence: None,
                    limit: 10,
                    now_unix_ms: 20,
                })
                .unwrap()
                .messages
        };
        assert!(
            history(&legacy)
                .iter()
                .any(|message| message.message_id == legacy_message)
        );
        send.mutation_id = id(2201);
        send.target = ServerConversationMessageTarget::DirectThread {
            thread_id: first_thread.clone(),
        };
        send.body_text = "Managed first".into();
        let mut forged_send = send.clone();
        forged_send.session = guest;
        assert_eq!(
            send_request(&forged_send).unwrap_err().kind(),
            ServerConversationErrorKind::NotFound
        );
        let accepted = send_request(&send).unwrap().0;
        let mut rich = ServerConversationContentMessageSendRequestV1 {
            version: 1,
            request: send.clone(),
            content: content(&send.body_text),
        };
        rich.request.mutation_id = id(2240);
        let send_content = |request: &ServerConversationContentMessageSendRequestV1| {
            store.send_content_idempotent(
                request,
                &grant("send-content", &request.request.mutation_id, request),
                10000,
            )
        };
        let rich_receipt = send_content(&rich).unwrap().0;
        let ingress = store.framework_ingress_batch(&workspace_id).unwrap();
        let event = ingress
            .iter()
            .find(|entry| entry.message.message_id == accepted.message.message_id)
            .unwrap();
        assert_eq!(&event.message.thread_id, first_thread);
        store
            .acknowledge_framework_ingress(&workspace_id, event.message.workspace_event_sequence)
            .unwrap();

        let close = ConversationSessionCloseRequestV1 {
            mutation_id: id(2104),
            session: first.session.session.clone(),
            expected_revision: 2,
        };
        let closed_first = receipt(
            store.server_session_close(&owner, &close, 13).unwrap(),
            Executed,
        );
        assert_eq!(closed_first.session.revision, 3);
        assert_eq!(closed_first.session.title, "Pinned name");
        assert_eq!(
            receipt(
                store.server_session_close(&owner, &close, 14).unwrap(),
                Reused
            ),
            closed_first
        );
        assert_eq!(
            receipt(
                store.server_session_rename(&owner, &rename, 14).unwrap(),
                Reused
            ),
            renamed
        );
        assert_eq!(
            store
                .server_session_list(&owner, &open, 14)
                .unwrap()
                .sessions,
            vec![second.session.clone()]
        );
        assert_eq!(
            store
                .server_session_list(&owner, &closed, 14)
                .unwrap()
                .sessions,
            vec![closed_first.session]
        );
        assert_eq!(
            send_request(&send).unwrap().0,
            accepted,
            "existing send replay is not cancelled by close"
        );
        assert_eq!(send_content(&rich).unwrap().0, rich_receipt);
        rich.request.mutation_id = id(2241);
        assert_eq!(
            send_content(&rich).unwrap_err().kind(),
            ServerConversationErrorKind::SessionClosed
        );
        send.mutation_id = id(2202);
        assert_eq!(
            send_request(&send).unwrap_err().kind(),
            ServerConversationErrorKind::SessionClosed
        );
        send.target = ServerConversationMessageTarget::Group {
            thread_id: first_thread.clone(),
        };
        assert!(
            send_request(&send).is_err(),
            "group target cannot bypass direct owner state"
        );
        send.target = ServerConversationMessageTarget::DirectThread {
            thread_id: second_thread.clone(),
        };
        assert_eq!(
            &send_request(&send).unwrap().0.thread.thread_id,
            second_thread
        );
        let late = store
            .publish_framework_reply(
                &workspace_id,
                first_thread,
                "accepted-late",
                "Accepted response",
                15,
            )
            .unwrap();
        assert!(
            history(first_thread)
                .iter()
                .any(|message| message.message_id == late)
        );
        assert_eq!(history(second_thread).len(), 1);
        assert!(
            store
                .publish_framework_reply(
                    &workspace_id,
                    second_thread,
                    "accepted-late",
                    "Wrong target",
                    16
                )
                .is_err()
        );

        observer.execute("UPDATE yichen_server.workspace_content_exports SET enabled=false WHERE workspace_id=$1 AND content_id='server.beichen_chat'", &[&workspace_id]).unwrap();
        assert_eq!(
            receipt(
                store.server_session_create(&owner, &create, 16).unwrap(),
                Reused
            ),
            first,
            "replay precedes current AI admission"
        );
        send.mutation_id = id(2203);
        assert_eq!(
            send_request(&send).unwrap_err().kind(),
            ServerConversationErrorKind::AccessDenied
        );
        observer.execute("UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=17 WHERE workspace_id=$1 AND member_id=$2", &[&workspace_id,&owner.member_id]).unwrap();
        assert_eq!(
            store
                .server_session_list(&owner, &open, 18)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .server_session_create(&owner, &create, 18)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );

        let viewer = principal('c', "viewer");
        let receiver = principal('d', "ai-source");
        let stranger = principal('e', "unrelated");
        assert!(
            store
                .personal_session_list(&viewer, &NativeFixture, &open, 20)
                .unwrap()
                .sessions
                .is_empty()
        );
        assert_eq!(observer.query_one("SELECT count(*) FROM yichen_server.conversation_scopes WHERE scope_kind='personal'", &[]).unwrap().get::<_,i64>(0), 0);
        store
            .personal_profile_publish(
                &receiver,
                &NativeFixture,
                &PersonalConversationProfilePublish {
                    revision: "managed-1".into(),
                    display_name: "Personal AI".into(),
                    avatar_data_url: None,
                },
                21,
            )
            .unwrap();
        store
            .personal_set_accepting(&receiver, &NativeFixture, true, 22)
            .unwrap();
        let contacts = store
            .personal_directory(&viewer, &NativeFixture, None, 30, 23)
            .unwrap();
        assert_eq!(contacts.contacts.len(), 1);
        let contact = &contacts.contacts[0];
        let mut create = ConversationSessionCreateRequestV1 {
            mutation_id: id(2300),
            target: ConversationSessionTargetV1::Actor {
                actor_id: contact.actor_id.clone(),
            },
            title: "Personal first".into(),
        };
        let revoked = ReaderFence::default();
        revoked.revoked.store(true, Ordering::SeqCst);
        assert_eq!(
            store
                .personal_session_create(&viewer, &revoked, &create, 24)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert!(
            store
                .personal_session_list(&viewer, &NativeFixture, &open, 24)
                .unwrap()
                .sessions
                .is_empty()
        );
        let first = receipt(
            store
                .personal_session_create(&viewer, &NativeFixture, &create, 24)
                .unwrap(),
            Executed,
        );
        assert_eq!(
            receipt(
                store
                    .personal_session_create(&viewer, &NativeFixture, &create, 24)
                    .unwrap(),
                Reused
            ),
            first
        );
        create.mutation_id = id(2301);
        let second = receipt(
            store
                .personal_session_create(&viewer, &NativeFixture, &create, 25)
                .unwrap(),
            Executed,
        );
        let first_thread = &first.session.session.conversation_id;
        assert_ne!(first.session.session, second.session.session);
        assert_ne!(*first_thread, contact.conversation_id);
        assert_eq!(
            store
                .personal_directory(&viewer, &NativeFixture, None, 30, 25)
                .unwrap()
                .contacts,
            contacts.contacts
        );
        assert!(
            store
                .personal_session_list(&stranger, &NativeFixture, &open, 25)
                .unwrap()
                .sessions
                .is_empty()
        );
        assert!(
            store
                .personal_history(&stranger, &NativeFixture, first_thread, None, 10, 25)
                .is_err()
        );
        assert!(
            store
                .personal_publish(
                    &stranger,
                    &NativeFixture,
                    &publish(&stranger, first_thread, "foreign", "Forbidden"),
                    25
                )
                .is_err()
        );

        let input = publish(
            &viewer,
            first_thread,
            "accepted-managed",
            "Personal accepted turn",
        );
        let original = store
            .personal_publish(&viewer, &NativeFixture, &input, 26)
            .unwrap();
        let mut rich = PersonalConversationContentPublishV1 {
            version: 1,
            request: publish(&viewer, first_thread, "rich-managed", "Other content"),
            content: content("Other content"),
        };
        let rich_receipt = store
            .personal_content_publish(&viewer, &NativeFixture, &rich, 26)
            .unwrap();
        let events = store
            .personal_pull(&receiver, &NativeFixture, None, 30, 27)
            .unwrap();
        let event = events
            .events
            .iter()
            .find(|event| event.text == "Personal accepted turn")
            .unwrap();
        assert_eq!(&event.conversation.id, first_thread);
        store
            .personal_ack(&receiver, &NativeFixture, &[event.event_id.clone()], 28)
            .unwrap();
        let close = ConversationSessionCloseRequestV1 {
            mutation_id: id(2302),
            session: first.session.session.clone(),
            expected_revision: 1,
        };
        assert_eq!(
            store
                .personal_session_close(&stranger, &NativeFixture, &close, 29)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::NotFound
        );
        store
            .personal_session_close(&viewer, &NativeFixture, &close, 29)
            .unwrap();
        assert_eq!(
            store
                .personal_publish(&viewer, &NativeFixture, &input, 30)
                .unwrap(),
            original
        );
        assert_eq!(
            store
                .personal_content_publish(&viewer, &NativeFixture, &rich, 30)
                .unwrap(),
            rich_receipt
        );
        rich.request.mutation_id = "rich-after-close".into();
        assert_eq!(
            store
                .personal_content_publish(&viewer, &NativeFixture, &rich, 30)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::SessionClosed
        );
        assert_eq!(
            store
                .personal_publish(
                    &viewer,
                    &NativeFixture,
                    &publish(&viewer, first_thread, "new-closed", "Forbidden"),
                    30
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::SessionClosed
        );
        store
            .personal_ai_publish(
                &receiver,
                &NativeFixture,
                &ai_publication("late-personal", event),
                31,
            )
            .unwrap();
        assert_eq!(
            store
                .personal_history(&viewer, &NativeFixture, first_thread, None, 10, 32)
                .unwrap()
                .messages
                .len(),
            3
        );
        assert!(
            store
                .personal_history(
                    &viewer,
                    &NativeFixture,
                    &second.session.session.conversation_id,
                    None,
                    10,
                    32
                )
                .unwrap()
                .messages
                .is_empty()
        );
    }));
    manager
        .stop(yichen_runtime::StopReason::ApplicationShutdown)
        .unwrap();
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
}
