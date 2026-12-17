use std::{fs, path::PathBuf};

use yichen_contracts::{
    IdempotencyContext, IdempotencyResultOrigin, ServerConversationGroupCreateRequest,
    ServerConversationGroupDissolveRequest, ServerConversationGroupsListRequest,
    ServerConversationMessageSendRequest, ServerConversationMessageTarget,
    ServerConversationMessageReceiptRequest,
    ServerConversationMessagesRequest, ServerConversationSessionRequest,
    ServerConversationThreadKind, ServerConversationThreadListRequest,
    ServerConversationThreadMembersRequest, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PostgresConversationStore, PostgresMembershipStore, PostgresServerStore,
    PostgresServerWorkspacePageStore, PostgresSessionStore, ServerConversationErrorKind,
    ServerConversationGroupAuthority, ServerOwnerRecord, ServerWorkspaceRecord,
    ServerWorkspaceState, server_migration_set,
};

#[path = "fixtures/legacy_threads.rs"]
mod legacy_threads;

fn grant(key: u128) -> IdempotencyContext {
    IdempotencyContext::new(
        format!("{key:032x}"),
        format!("{key:064x}"),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("idempotency")
}

fn create(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    name: &str,
    participants: &[String],
    key: u128,
) -> yichen_contracts::ServerConversationGroupSummary {
    let idempotency = grant(key);
    let request = ServerConversationGroupCreateRequest {
        session: session.clone(),
        mutation_id: idempotency.key.clone(),
        display_name: name.into(),
        member_ids: participants.to_vec(),
        created_at_unix_ms: 1_000,
    };
    let (group, origin) = store
        .create_group_idempotent(&request, &idempotency, 100_000)
        .expect("create group");
    assert_eq!(origin, IdempotencyResultOrigin::Executed);
    let (replay, origin) = store
        .create_group_idempotent(&request, &idempotency, 100_000)
        .expect("create replay");
    assert_eq!(replay, group);
    assert_eq!(origin, IdempotencyResultOrigin::Reused);
    group
}

fn list(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
) -> yichen_contracts::ServerConversationThreadPage {
    store
        .list_threads(&ServerConversationThreadListRequest {
            session: session.clone(),
            snapshot_workspace_event_sequence: None,
            before_workspace_event_sequence: None,
            before_thread_id: None,
            limit: 64,
            now_unix_ms: 1_001,
        })
        .expect("threads")
}

fn read_members(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    thread: &str,
) -> Result<
    yichen_contracts::ServerConversationThreadMembersPage,
    yichen_server::ServerConversationError,
> {
    store.thread_members(&ServerConversationThreadMembersRequest {
        session: session.clone(),
        thread_id: thread.into(),
        after_member_id: None,
        limit: 100,
        now_unix_ms: 1_001,
    })
}

fn read_messages(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    thread: &str,
) -> Result<yichen_contracts::ServerConversationMessagePage, yichen_server::ServerConversationError>
{
    store.messages(&ServerConversationMessagesRequest {
        session: session.clone(),
        thread_id: thread.into(),
        before_thread_sequence: None,
        limit: 100,
        now_unix_ms: 1_001,
    })
}

fn send(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    target: ServerConversationMessageTarget,
    key: u128,
) -> Result<
    yichen_contracts::ServerConversationMessageSendResult,
    yichen_server::ServerConversationError,
> {
    let idempotency = grant(key);
    store
        .send_idempotent(
            &ServerConversationMessageSendRequest {
                session: session.clone(),
                mutation_id: idempotency.key.clone(),
                target,
                reply_to_message_id: None,
                body_text: "Private group body".into(),
                created_at_unix_ms: 1_001,
            },
            &idempotency,
            100_000,
        )
        .map(|(result, _)| result)
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn groups_preserve_legacy_history_and_enforce_membership_creator_and_local_host_boundaries() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let temp = std::env::temp_dir()
        .canonicalize()
        .expect("temporary directory");
    let root = temp.join(format!("yichen-group-test-{}", std::process::id()));
    fs::create_dir(&root).expect("fresh isolated root");
    let root = root.canonicalize().expect("owned root");
    assert!(root.starts_with(&temp) && root != temp);
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("g".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().expect("catalog");
        let workspace = "a".repeat(32);
        let database = WorkspaceDatabaseKey::new(workspace.clone()).expect("key");
        let target = DatabaseTarget::workspace(&database);
        catalog
            .ensure_workspace_database(&database)
            .expect("database");
        let migrations = server_migration_set().expect("migrations");
        let previous = MigrationSet::new(
            migrations.module().clone(),
            migrations.migrations()[..24].to_vec(),
        )
        .expect("legacy schema");
        catalog
            .apply_migrations(&target, &previous)
            .expect("legacy migrations");
        let owner_person = "e".repeat(64);
        let owner_device = "1".repeat(32);
        let server = "b".repeat(32);
        let store = PostgresServerStore::new(catalog.connect(&target).expect("connect"));
        store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server.clone(),
                    display_name: "Groups".into(),
                    server_public_key: "c".repeat(64),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: owner_person.clone(),
                    identity_public_key: "f".repeat(64),
                    device_id: owner_device.clone(),
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: 1,
                },
            )
            .expect("prepare");
        store.activate(&workspace, 2).expect("activate");
        let members = PostgresMembershipStore::new(store.into_client().expect("client"));
        members
            .ensure_owner_principal(&workspace, 10)
            .expect("owner principal");
        let mut client = members.into_client().expect("client");
        let pages = PostgresServerWorkspacePageStore::new(catalog.connect(&target).expect("pages"));
        let original_generation: i64 = client
            .query_one(
                "SELECT policy_generation FROM yichen_server.policy_state WHERE workspace_id = $1",
                &[&workspace],
            )
            .expect("original policy")
            .get(0);
        pages
            .set_content_access(
                &workspace,
                "server.beichen_chat",
                true,
                &["core_administrator".into(), "member".into()],
                original_generation as u64,
                20,
            )
            .expect("publish existing host actor");
        let actor =
            PostgresConversationStore::new(catalog.connect(&target).expect("framework actor"))
                .synchronize_framework_actor(&workspace, "Host assistant", None, 21)
                .expect("existing framework actor");
        let generation: i64 = client
            .query_one(
                "SELECT policy_generation FROM yichen_server.policy_state WHERE workspace_id = $1",
                &[&workspace],
            )
            .expect("policy")
            .get(0);
        let mut sessions = Vec::new();
        for (index, name) in [(3_u128, "Alice"), (4, "Bob"), (5, "Carol")] {
            let member = format!("{index:032x}");
            let person = format!("{index:064x}");
            let session = format!("{:032x}", index + 100);
            let device = format!("{:032x}", index + 200);
            client.execute("INSERT INTO yichen_server.members (member_id, workspace_id, server_id, person_id, display_name, role, status, group_ids_json, policy_generation, created_at_unix_ms, updated_at_unix_ms, primary_role_id) VALUES ($1,$2,$3,$4,$5,'member','active','[]',$6,10,10,'member')", &[&member, &workspace, &server, &person, &name, &generation]).expect("fixture member");
            client.execute("INSERT INTO yichen_server.short_sessions (session_id, workspace_id, server_id, member_id, person_id, device_id, policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms, idle_expires_at_unix_ms, expires_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7,'active',10,10,100000,100000)", &[&session, &workspace, &server, &member, &person, &device, &generation]).expect("fixture session");
            sessions.push(ServerConversationSessionRequest {
                workspace_id: workspace.clone(),
                session_id: session,
                member_id: member,
                session_policy_generation: generation as u64,
            });
        }
        let alice = &sessions[0];
        let bob = &sessions[1];
        let carol = &sessions[2];
        let public_thread = "6".repeat(32);
        let direct_thread = "7".repeat(32);
        for (thread, kind, low, high, sequence) in [
            (&public_thread, "public_room", None, None, 1_i64),
            (
                &direct_thread,
                "direct",
                Some(alice.member_id.clone()),
                Some(bob.member_id.clone()),
                2_i64,
            ),
        ] {
            client.execute("INSERT INTO yichen_server.conversation_threads (thread_id,workspace_id,thread_kind,direct_member_low_id,direct_member_high_id,latest_thread_sequence,latest_workspace_event_sequence,created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,$3,$4,$5,1,$6,1000,1000)", &[thread, &workspace, &kind, &low, &high, &sequence]).expect("legacy thread fixture");
            client.execute("INSERT INTO yichen_server.conversation_messages (message_id,workspace_id,thread_id,author_member_id,author_display_name,author_role_id,author_role_label,author_role_kind,body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms) VALUES ($1,$2,$3,$4,'Alice','member','Member','member','Legacy body',1,$5,1000)", &[&format!("{:032x}", sequence + 500), &workspace, thread, &alice.member_id, &sequence]).expect("legacy message fixture");
        }
        client.execute("UPDATE yichen_server.conversation_workspace_sequences SET last_event_sequence = 2 WHERE workspace_id = $1", &[&workspace]).expect("legacy sequence");
        let snapshot = |client: &mut postgres::Client, table: &str| -> String {
            client.query_one(&format!("SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text)::text, '[]') FROM yichen_server.{table} t"), &[]).expect("snapshot").get(0)
        };
        let old_threads = snapshot(&mut client, "conversation_threads");
        let old_messages = snapshot(&mut client, "conversation_messages");
        let old_members = snapshot(&mut client, "members");
        let checks = |client: &mut postgres::Client| -> std::collections::BTreeMap<String, String> {
            client.query("SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 'yichen_server.conversation_threads'::regclass AND contype = 'c'", &[]).expect("real legacy constraint definitions").into_iter().map(|row| (row.get(0), row.get(1))).collect()
        };
        let old_checks = checks(&mut client);
        assert!(old_checks["conversation_threads_check1"].contains("thread_kind"));
        catalog
            .apply_migrations(&target, &migrations)
            .expect("additive group upgrade");
        legacy_threads::assert_session_upgrade(
            &old_threads,
            &snapshot(&mut client, "conversation_threads"),
        );
        let mut expected_messages: serde_json::Value = serde_json::from_str(&old_messages).unwrap();
        for message in expected_messages.as_array_mut().unwrap() {
            let fields = message.as_object_mut().unwrap();
            fields.insert("author_kind".into(), serde_json::json!("human"));
            for name in ["author_native_principal_id", "author_source_device_id",
                "author_source_workspace_id", "author_avatar_data_url", "pdi_author_origin_json"] {
                fields.insert(name.into(), serde_json::Value::Null);
            }
        }
        assert_eq!(serde_json::from_str::<serde_json::Value>(&snapshot(&mut client, "conversation_messages")).unwrap(),
            expected_messages, "legacy fields stay exact; additive author fields use their migration defaults");
        assert_eq!(snapshot(&mut client, "members"), old_members);
        let new_checks = checks(&mut client);
        for (name, definition) in &old_checks {
            if name != "conversation_threads_thread_kind_check"
                && name != "conversation_threads_check1"
            {
                assert_eq!(
                    new_checks.get(name),
                    Some(definition),
                    "unrelated time and sequence checks remain exact"
                );
            }
        }
        let conversation =
            PostgresConversationStore::new(catalog.connect(&target).expect("conversation"));
        assert_eq!(
            read_messages(&conversation, bob, &direct_thread)
                .expect("legacy direct readable")
                .messages
                .len(),
            1
        );
        assert_eq!(
            read_messages(&conversation, carol, &public_thread)
                .expect("public readable")
                .messages
                .len(),
            1
        );
        assert!(read_messages(&conversation, carol, &direct_thread).is_err());
        let private = create(
            &conversation,
            alice,
            "Private testers",
            &[bob.member_id.clone()],
            11_000,
        );
        let group_members =
            read_members(&conversation, alice, &private.thread_id).expect("actual group members");
        assert_eq!(group_members.kind, ServerConversationThreadKind::Group);
        assert_eq!(
            group_members.creator_member_id.as_deref(),
            Some(alice.member_id.as_str())
        );
        assert_eq!(group_members.members.len(), 2);
        assert!(
            group_members
                .members
                .iter()
                .all(|member| member.presence.is_none()),
            "offline members remain participants"
        );
        assert!(
            list(&conversation, bob)
                .threads
                .iter()
                .any(|thread| thread.thread_id == private.thread_id
                    && thread.display_name == "Private testers")
        );
        assert!(
            !list(&conversation, carol)
                .threads
                .iter()
                .any(|thread| thread.thread_id == private.thread_id)
        );
        for forbidden in [
            read_members(&conversation, carol, &private.thread_id).is_err(),
            read_messages(&conversation, carol, &private.thread_id).is_err(),
            send(
                &conversation,
                carol,
                ServerConversationMessageTarget::Group {
                    thread_id: private.thread_id.clone(),
                },
                11_001,
            )
            .is_err(),
            conversation
                .live_poll(carol, &private.thread_id, "privacy", 1_001)
                .is_err(),
        ] {
            assert!(
                forbidden,
                "non-participant cannot obtain or send group content"
            );
        }
        let sent = send(
            &conversation,
            bob,
            ServerConversationMessageTarget::Group {
                thread_id: private.thread_id.clone(),
            },
            11_002,
        )
        .expect("participant send");
        assert_eq!(sent.thread.kind, ServerConversationThreadKind::Group);
        assert_eq!(sent.thread.display_name, private.display_name);
        let receipt_request = ServerConversationMessageReceiptRequest {
            session: bob.clone(), mutation_id: grant(11_002).key,
            request_fingerprint: grant(11_002).request_fingerprint, now_unix_ms: 1_002,
        };
        let receipt = conversation.message_receipt(&receipt_request).expect("read original receipt only");
        assert_eq!(receipt.result.as_ref(), Some(&sent));
        assert_eq!(receipt.expires_at_unix_ms, Some(100_000));
        let mut mismatch = receipt_request.clone();
        mismatch.request_fingerprint = "f".repeat(64);
        assert_eq!(conversation.message_receipt(&mismatch).unwrap_err().kind(),
            ServerConversationErrorKind::IdempotencyConflict);
        let mut other_member = receipt_request.clone();
        other_member.session = carol.clone();
        assert!(conversation.message_receipt(&other_member).expect("no foreign receipt").result.is_none());
        let mut absent = receipt_request.clone();
        absent.mutation_id = grant(11_003).key;
        assert!(conversation.message_receipt(&absent).expect("missing is unknown").result.is_none());
        let mut receipt_storage = catalog.connect(&target).expect("receipt expiry fixture");
        receipt_storage.execute("UPDATE yichen_server.remote_capability_replays SET expires_at_unix_ms=1002
            WHERE workspace_id=$1 AND member_id=$2 AND idempotency_key=$3",
            &[&workspace, &bob.member_id, &receipt_request.mutation_id]).unwrap();
        let mut expired = receipt_request.clone();
        expired.now_unix_ms = 1_002;
        assert!(conversation.message_receipt(&expired).expect("expired is unknown").result.is_none());
        assert_eq!(read_messages(&conversation, bob, &private.thread_id).unwrap().messages.len(), 1,
            "receipt lookup does not resubmit the mutation");
        let retained_message = sent.message.message_id;
        let outside = create(
            &conversation,
            bob,
            "Bob and Carol",
            &[carol.member_id.clone()],
            12_000,
        );
        let owner = PostgresSessionStore::new(catalog.connect(&target).expect("sessions"))
            .establish_owner_local(&workspace, &owner_person, &owner_device, 900)
            .expect("normal authenticated local owner");
        let owner_session = ServerConversationSessionRequest {
            workspace_id: workspace.clone(),
            session_id: owner.session_id,
            member_id: owner.member_id,
            session_policy_generation: owner.policy_generation,
        };
        let request = ServerConversationGroupsListRequest {
            session: owner_session.clone(),
            after_thread_id: None,
            limit: 64,
            now_unix_ms: 1_001,
        };
        assert_eq!(
            conversation
                .manage_groups(&request, ServerConversationGroupAuthority::Creator)
                .expect_err("remote owner authority is not host management")
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert!(
            conversation
                .manage_groups(&request, ServerConversationGroupAuthority::LocalHost)
                .expect("host metadata")
                .groups
                .iter()
                .any(|group| group.thread_id == outside.thread_id)
        );
        assert!(read_messages(&conversation, &owner_session, &outside.thread_id).is_err());
        assert!(read_members(&conversation, &owner_session, &outside.thread_id).is_err());
        let dissolving =
            |session: &ServerConversationSessionRequest, thread: &str, key: u128, authority| {
                let idempotency = grant(key);
                conversation.dissolve_group_idempotent(
                    &ServerConversationGroupDissolveRequest {
                        session: session.clone(),
                        mutation_id: idempotency.key.clone(),
                        thread_id: thread.into(),
                        dissolved_at_unix_ms: 1_002,
                    },
                    authority,
                    &idempotency,
                    100_000,
                )
            };
        assert!(
            dissolving(
                bob,
                &private.thread_id,
                13_000,
                ServerConversationGroupAuthority::Creator
            )
            .is_err()
        );
        assert!(
            dissolving(
                &owner_session,
                &outside.thread_id,
                13_001,
                ServerConversationGroupAuthority::Creator
            )
            .is_err()
        );
        assert!(
            dissolving(
                alice,
                &outside.thread_id,
                13_002,
                ServerConversationGroupAuthority::LocalHost
            )
            .is_err()
        );
        assert!(
            dissolving(
                &owner_session,
                &public_thread,
                13_003,
                ServerConversationGroupAuthority::LocalHost
            )
            .is_err(),
            "default public room can never be dissolved"
        );
        dissolving(
            &owner_session,
            &outside.thread_id,
            13_004,
            ServerConversationGroupAuthority::LocalHost,
        )
        .expect("host dissolves another creator's group");
        let (dissolved, _) = dissolving(
            alice,
            &private.thread_id,
            13_005,
            ServerConversationGroupAuthority::Creator,
        )
        .expect("creator dissolve");
        assert_eq!(
            dissolving(
                alice,
                &private.thread_id,
                13_005,
                ServerConversationGroupAuthority::Creator
            )
            .expect("dissolve replay"),
            (dissolved, IdempotencyResultOrigin::Reused)
        );
        assert!(read_messages(&conversation, alice, &private.thread_id).is_err());
        assert!(read_members(&conversation, bob, &private.thread_id).is_err());
        assert!(
            send(
                &conversation,
                bob,
                ServerConversationMessageTarget::Group {
                    thread_id: private.thread_id.clone()
                },
                13_006
            )
            .is_err()
        );
        assert!(
            conversation
                .live_poll(alice, &private.thread_id, "dissolved", 1_003)
                .is_err()
        );
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE message_id = $1", &[&retained_message]).expect("retained audit").get::<_, i64>(0), 1);
        let invited = create(
            &conversation,
            alice,
            "Explicit invitation",
            &[bob.member_id.clone(), actor.actor_id.clone()],
            14_000,
        );
        let not_invited = create(
            &conversation,
            alice,
            "No assistant",
            &[bob.member_id.clone()],
            14_001,
        );
        let invited_send = send(
            &conversation,
            alice,
            ServerConversationMessageTarget::Group {
                thread_id: invited.thread_id.clone(),
            },
            14_002,
        )
        .expect("invited group message");
        send(
            &conversation,
            alice,
            ServerConversationMessageTarget::Group {
                thread_id: not_invited.thread_id.clone(),
            },
            14_003,
        )
        .expect("private group message");
        let ingress = conversation
            .framework_ingress_batch(&workspace)
            .expect("filtered host ingress");
        assert!(ingress.iter().any(|entry| entry.message.message_id
            == invited_send.message.message_id
            && entry.group));
        assert!(
            !ingress
                .iter()
                .any(|entry| entry.message.thread_id == not_invited.thread_id)
        );
        assert!(
            conversation
                .publish_framework_reply(
                    &workspace,
                    &not_invited.thread_id,
                    "forbidden-group-reply",
                    "No",
                    1_012
                )
                .is_err()
        );
        conversation
            .publish_framework_reply(
                &workspace,
                &invited.thread_id,
                "invited-group-reply",
                "Yes",
                1_012,
            )
            .expect("invited host reply");
        dissolving(
            alice,
            &invited.thread_id,
            14_004,
            ServerConversationGroupAuthority::Creator,
        )
        .expect("dissolve invited group");
        assert!(
            conversation
                .publish_framework_reply(
                    &workspace,
                    &invited.thread_id,
                    "after-dissolve",
                    "No",
                    1_013
                )
                .is_err()
        );
        for index in 0..66_u128 {
            create(
                &conversation,
                alice,
                "Empty group",
                &[bob.member_id.clone()],
                20_000 + index,
            );
        }
        let first = list(&conversation, alice);
        assert_eq!(
            first.next_before_workspace_event_sequence,
            Some(0),
            "empty groups paginate without fake messages"
        );
        let second = conversation
            .list_threads(&ServerConversationThreadListRequest {
                session: alice.clone(),
                snapshot_workspace_event_sequence: Some(first.snapshot_workspace_event_sequence),
                before_workspace_event_sequence: first.next_before_workspace_event_sequence,
                before_thread_id: first.next_before_thread_id.clone(),
                limit: 64,
                now_unix_ms: 1_001,
            })
            .expect("zero-event pagination");
        let first_ids = first
            .threads
            .iter()
            .map(|thread| &thread.thread_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert!(
            second
                .threads
                .iter()
                .all(|thread| !first_ids.contains(&thread.thread_id))
        );
        assert!(second.next_before_thread_id.is_none());
        assert_owner_room_publication(
            catalog.connect(&target).expect("source client"),
            catalog.connect(&target).expect("source reader"),
            alice,
            bob,
            &owner_session,
            &owner_person,
            &server,
        );
        assert_workspace_liveness(
            &mut catalog.connect(&target).expect("liveness client"),
            alice,
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated database");
    assert!(root.starts_with(&temp) && root != temp);
    fs::remove_dir_all(&root).expect("remove owned test data");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn assert_owner_room_publication(
    mut client: postgres::Client,
    reader_client: postgres::Client,
    viewer: &ServerConversationSessionRequest,
    guest: &ServerConversationSessionRequest,
    owner: &ServerConversationSessionRequest,
    owner_person: &str,
    server_id: &str,
) {
    use yichen_contracts::{ServerPixelRoomPresenceListRequest, ServerPixelRoomSessionRequest};
    use yichen_server::{PixelRoomPublishedWorld, PostgresPixelRoomStore};
    // Old membership is qualification, not an actor-instance quota or current connection.
    for index in 300_u128..335 {
        client
            .execute(
                "INSERT INTO yichen_server.members (member_id,workspace_id,server_id,person_id,
             display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,
             updated_at_unix_ms,primary_role_id)
             VALUES ($1,$2,$3,$4,'Offline history','member','active','[]',$5,10,10,'member')",
                &[
                    &format!("{index:032x}"),
                    &viewer.workspace_id,
                    &server_id,
                    &format!("{index:064x}"),
                    &(viewer.session_policy_generation as i64),
                ],
            )
            .expect("offline member qualification");
    }
    for session in [owner, guest] {
        let device: String = client
            .query_one(
                "SELECT device_id FROM yichen_server.short_sessions WHERE session_id=$1",
                &[&session.session_id],
            )
            .expect("actual session device")
            .get(0);
        client
            .execute(
                "INSERT INTO yichen_server.member_devices (workspace_id,member_id,device_id,
             device_public_key,device_name,device_type,status,added_at_unix_ms)
             VALUES ($1,$2,$3,$4,'Owner source fixture','desktop','allowed',10)
             ON CONFLICT (member_id,device_id) DO NOTHING",
                &[
                    &session.workspace_id,
                    &session.member_id,
                    &device,
                    &"a".repeat(64),
                ],
            )
            .expect("allowed actual device");
    }
    let interactions = PostgresSessionStore::new(client);
    for session in [owner, guest] {
        interactions
            .record_successful_interaction(&session.session_id, 1_001)
            .expect("authenticated workspace connection");
    }
    let mut world: serde_json::Value = serde_json::from_str(include_str!(
        "../../../apps/yichen-desktop-ui/src/modules/pixel-room/world-template.json"
    ))
    .expect("original source template");
    world["ownerId"] = serde_json::json!(owner_person);
    let source = PixelRoomPublishedWorld::new(owner_person, &"9".repeat(32), 0, world.to_string())
        .expect("owner-native publication");
    let store = PostgresPixelRoomStore::new(reader_client);
    let request = ServerPixelRoomPresenceListRequest {
        session: ServerPixelRoomSessionRequest {
            workspace_id: viewer.workspace_id.clone(),
            session_id: viewer.session_id.clone(),
            member_id: viewer.member_id.clone(),
            session_policy_generation: viewer.session_policy_generation,
        },
        now_unix_ms: 1_002,
    };
    let snapshot = store
        .published_world_presences(&request, &source)
        .expect("offline history cannot exhaust current actor capacity");
    let actors = snapshot
        .actors
        .iter()
        .map(|actor| actor.actor_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        actors,
        std::collections::BTreeSet::from([
            "owner",
            "beichen",
            &format!("member:{}", guest.member_id),
        ])
    );
    assert_eq!(snapshot.current_member_id, viewer.member_id);
    assert!(
        snapshot
            .actors
            .iter()
            .all(|actor| actor.expires_at_unix_ms.is_none())
    );
    assert_eq!(snapshot.world_revision, source.revision());
    let mut client = interactions.into_client().expect("fixture cleanup client");
    let guest_person: String = client
        .query_one(
            "SELECT person_id FROM yichen_server.members WHERE workspace_id=$1 AND member_id=$2",
            &[&guest.workspace_id, &guest.member_id],
        )
        .expect("real guest identity")
        .get(0);
    let guest_device: String = client
        .query_one(
            "SELECT device_id FROM yichen_server.short_sessions WHERE session_id=$1",
            &[&guest.session_id],
        )
        .expect("real guest publisher")
        .get(0);
    let guest_session = ServerPixelRoomSessionRequest { workspace_id: guest.workspace_id.clone(),
        session_id: guest.session_id.clone(), member_id: guest.member_id.clone(),
        session_policy_generation: guest.session_policy_generation };
    assert!(store.initialize_published_appearance_position(&guest_session, &guest.member_id,
        &guest_device, &source, 1_002).expect("accepted appearance initializes absent position"));
    let before: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p
        WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",
        &[&guest.workspace_id,&guest.member_id]).unwrap().get(0);
    assert!(!store.initialize_published_appearance_position(&guest_session, &guest.member_id,
        &guest_device, &source, 1_003).expect("placement reconciliation is create-only"));
    let after: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p
        WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",
        &[&guest.workspace_id,&guest.member_id]).unwrap().get(0);
    assert_eq!(before, after, "reconnect or metadata replacement cannot reset position");
    assert!(store.initialize_published_appearance_position(&guest_session, &owner.member_id,
        &guest_device, &source, 1_003).is_err(), "member cannot initialize another member or the host");
    assert_eq!(
        store
            .published_appearance_person(
                &request.session,
                &guest.member_id,
                Some(&guest_device),
                1_002
            )
            .expect("authenticated guest appearance"),
        guest_person
    );
    assert!(
        store
            .published_appearance_person(&request.session, &format!("{:032x}", 300), None, 1_002)
            .is_err(),
        "offline membership cannot read cached shape"
    );
    assert!(
        store
            .published_appearance_person(
                &request.session,
                &guest.member_id,
                Some(&"0".repeat(32)),
                1_002
            )
            .is_err(),
        "wrong publisher device denied before cache"
    );
    let mut foreign_scope = request.session.clone();
    foreign_scope.workspace_id = "0".repeat(32);
    assert!(
        store
            .published_appearance_person(&foreign_scope, &guest.member_id, None, 1_002)
            .is_err(),
        "other workspace cannot reuse member cache"
    );
    let mut forged_member = request.session.clone();
    forged_member.member_id = owner.member_id.clone();
    assert!(
        store
            .published_appearance_person(&forged_member, &guest.member_id, None, 1_002)
            .is_err(),
        "caller cannot claim local owner identity"
    );
    let second_device = "6".repeat(32);
    client.execute("INSERT INTO yichen_server.member_devices (workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms) VALUES ($1,$2,$3,$4,'Other authenticated device','desktop','allowed',10)", &[&guest.workspace_id,&guest.member_id,&second_device,&"a".repeat(64)]).expect("allowed second device");
    client
        .execute(
            "INSERT INTO yichen_server.member_device_interactions VALUES ($1,$2,$3,1001)",
            &[&guest.workspace_id, &guest.member_id, &second_device],
        )
        .expect("second-device liveness fixture");
    client.execute("UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=1002 WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",&[&guest.workspace_id,&guest.member_id,&guest_device]).expect("revoke cached publisher");
    assert_eq!(
        store
            .published_appearance_person(&request.session, &guest.member_id, None, 1_002)
            .expect("member remains connected on another device"),
        guest_person
    );
    assert!(
        store
            .published_appearance_person(
                &request.session,
                &guest.member_id,
                Some(&guest_device),
                1_002
            )
            .is_err(),
        "revoked publisher does not regain access through cache"
    );
    let publishers = store
        .published_appearance_publishers(&request.session, 1_002)
        .expect("bounded allowed publisher directory");
    assert!(publishers.contains(&(guest.member_id.clone(), second_device.clone())));
    assert!(!publishers.contains(&(guest.member_id.clone(), guest_device.clone())));
    client.execute("UPDATE yichen_server.member_devices SET status='allowed',revoked_at_unix_ms=NULL WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",&[&guest.workspace_id,&guest.member_id,&guest_device]).expect("restore isolated publisher fixture");
    for session in [owner, guest] {
        client
            .execute(
                "DELETE FROM yichen_server.member_device_interactions
                        WHERE workspace_id=$1 AND member_id=$2",
                &[&session.workspace_id, &session.member_id],
            )
            .expect("isolate later liveness fixture");
    }
}

fn assert_workspace_liveness(
    client: &mut postgres::Client,
    member: &ServerConversationSessionRequest,
) {
    use yichen_server::{WORKSPACE_DISCONNECT_GRACE_MS, workspace_connected_member_ids};

    let device = "f".repeat(32);
    let second_device = "e".repeat(32);
    let record = client
        .query_one(
            "SELECT device_id FROM yichen_server.short_sessions WHERE session_id = $1",
            &[&member.session_id],
        )
        .expect("authenticated device");
    let authenticated_device: String = record.get(0);
    for id in [&authenticated_device, &second_device, &device] {
        client
            .execute(
                "INSERT INTO yichen_server.member_devices (workspace_id,member_id,device_id,
             device_public_key,device_name,device_type,status,added_at_unix_ms)
             VALUES ($1,$2,$3,$4,'Liveness fixture','desktop','allowed',10)
             ON CONFLICT (member_id,device_id) DO NOTHING",
                &[&member.workspace_id, &member.member_id, id, &"a".repeat(64)],
            )
            .expect("allowed fixture device");
    }
    // Controlled fixture times test the SQL read contract independently of
    // the authenticated session-derived production writer.
    client
        .execute(
            "INSERT INTO yichen_server.member_device_interactions VALUES ($1,$2,$3,1001)",
            &[
                &member.workspace_id,
                &member.member_id,
                &authenticated_device,
            ],
        )
        .expect("initial connection evidence");
    let boundary = 1001 + WORKSPACE_DISCONNECT_GRACE_MS;
    assert!(
        workspace_connected_member_ids(client, &member.workspace_id, boundary)
            .expect("boundary")
            .contains(&member.member_id)
    );
    assert!(
        !workspace_connected_member_ids(client, &member.workspace_id, boundary + 1)
            .expect("disconnected")
            .contains(&member.member_id)
    );
    assert!(
        workspace_connected_member_ids(client, &"0".repeat(32), boundary)
            .expect("other source")
            .is_empty()
    );
    client
        .execute(
            "INSERT INTO yichen_server.member_device_interactions VALUES ($1,$2,$3,70000)",
            &[&member.workspace_id, &member.member_id, &second_device],
        )
        .expect("second device heartbeat");
    assert!(
        workspace_connected_member_ids(client, &member.workspace_id, boundary + 1)
            .expect("multi-device")
            .contains(&member.member_id)
    );
    client
        .execute(
            "UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=70001
         WHERE member_id=$1 AND device_id=$2",
            &[&member.member_id, &second_device],
        )
        .expect("device revoked");
    assert!(
        !workspace_connected_member_ids(client, &member.workspace_id, boundary + 1)
            .expect("revoked device excluded")
            .contains(&member.member_id)
    );
    client
        .execute(
            "INSERT INTO yichen_server.member_device_interactions VALUES ($1,$2,$3,$4)",
            &[
                &member.workspace_id,
                &member.member_id,
                &device,
                &((boundary + 2) as i64),
            ],
        )
        .expect("future evidence fixture");
    assert!(
        !workspace_connected_member_ids(client, &member.workspace_id, boundary + 1)
            .expect("future evidence excluded")
            .contains(&member.member_id)
    );
    client.execute(
        "UPDATE yichen_server.member_device_interactions SET last_successful_interaction_at_unix_ms=70000
         WHERE member_id=$1 AND device_id=$2", &[&member.member_id, &device],
    ).expect("valid recent evidence");
    client
        .execute(
            "UPDATE yichen_server.members SET status='suspended' WHERE member_id=$1",
            &[&member.member_id],
        )
        .expect("suspended membership");
    assert!(
        !workspace_connected_member_ids(client, &member.workspace_id, boundary + 1)
            .expect("suspended member excluded")
            .contains(&member.member_id)
    );
    assert_eq!(
        client
            .query_one(
                "SELECT COUNT(*) FROM yichen_server.members WHERE member_id=$1",
                &[&member.member_id]
            )
            .expect("member preserved")
            .get::<_, i64>(0),
        1
    );
}
