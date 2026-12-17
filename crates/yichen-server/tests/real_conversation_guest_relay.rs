use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use yichen_contracts::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PixelRoomPublishedWorld, PostgresConversationStore, PostgresMembershipStore,
    PostgresPixelRoomStore, PostgresServerStore, PostgresSessionStore, ServerConversationErrorKind,
    ServerOwnerRecord, ServerWorkspaceRecord, ServerWorkspaceState, server_migration_set,
};

const NOW: u64 = 1_900_000_000_000;
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[path = "fixtures/guest_media_scenario.rs"]
mod guest_media_scenario;
#[path = "fixtures/guest_publication_parts_scenario.rs"]
mod guest_publication_parts_scenario;

fn key(value: u64) -> String {
    format!("{value:032x}")
}

fn grant<T: Serialize>(action: &str, mutation: &str, request: &T) -> IdempotencyContext {
    let encoded = serde_json::to_vec(&json!({"action":action,"arguments":request})).unwrap();
    IdempotencyContext::new(
        mutation,
        format!("{:x}", Sha256::digest(encoded)),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .unwrap()
}

fn register(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    request: &ServerConversationGuestAiRegisterRequest,
) -> ServerConversationGuestAiRegisterResult {
    store
        .register_guest_ai_idempotent(
            session,
            request,
            NOW + 10,
            &grant("register", &request.mutation_id, request),
            NOW + 86_400_000,
        )
        .unwrap_or_else(|error| {
            panic!(
                "register mutation={} member={} source={} enabled={}: {error:?}",
                request.mutation_id,
                session.member_id,
                request.source_workspace_id,
                request.enabled
            )
        })
        .0
}

fn send(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    target: ServerConversationMessageTarget,
    text: &str,
    id: u64,
) -> ServerConversationMessageSendResult {
    let request = ServerConversationMessageSendRequest {
        session: session.clone(),
        mutation_id: key(id),
        target,
        reply_to_message_id: None,
        body_text: text.into(),
        created_at_unix_ms: NOW + id,
    };
    store
        .send_idempotent(
            &request,
            &grant("send", &request.mutation_id, &request),
            NOW + 86_400_000,
        )
        .unwrap()
        .0
}

fn pull(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    source: &str,
) -> ServerConversationGuestAiPullResult {
    store
        .guest_ai_pull(
            session,
            &ServerConversationGuestAiPullRequest {
                source_workspace_id: source.into(),
            },
            NOW + 1000,
        )
        .unwrap()
}

fn ack(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    source: &str,
    actor: &str,
    sequence: u64,
    id: u64,
) -> ServerConversationGuestAiAckResult {
    let request = ServerConversationGuestAiAckRequest {
        mutation_id: key(id),
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        sequence,
    };
    store
        .acknowledge_guest_ai_idempotent(
            session,
            &request,
            NOW + 1000,
            &grant("ack", &request.mutation_id, &request),
            NOW + 86_400_000,
        )
        .unwrap()
        .0
}

fn publication(
    source: &str,
    actor: &str,
    thread: &str,
    id: u64,
    text: &str,
) -> ServerConversationGuestAiPublishRequest {
    ServerConversationGuestAiPublishRequest {
        mutation_id: key(id),
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        conversation_id: thread.into(),
        publication_id: format!("local-outbox-{id}"),
        text: text.into(),
    }
}

fn publish(
    store: &PostgresConversationStore,
    session: &ServerConversationSessionRequest,
    request: &ServerConversationGuestAiPublishRequest,
) -> (
    ServerConversationGuestAiPublishResult,
    IdempotencyResultOrigin,
) {
    store
        .publish_guest_ai_idempotent(
            session,
            request,
            NOW + 1000,
            &grant("publish", &request.mutation_id, request),
            NOW + 86_400_000,
        )
        .unwrap()
}

fn named_group_exchange(
    store: &PostgresConversationStore,
    guest: &ServerConversationSessionRequest,
    outsider: &ServerConversationSessionRequest,
    source: &str,
    host_actor: &str,
    guest_actor: &str,
) {
    let workspace = &guest.workspace_id;
    let mut member_ids = vec![host_actor.to_owned(), guest_actor.to_owned()];
    member_ids.sort();
    let create = ServerConversationGroupCreateRequest {
        session: guest.clone(),
        mutation_id: key(61),
        display_name: "Harbor".into(),
        member_ids,
        created_at_unix_ms: NOW + 61,
    };
    let group = store
        .create_group_idempotent(
            &create,
            &grant("group", &create.mutation_id, &create),
            NOW + 86_400_000,
        )
        .unwrap()
        .0;
    assert_eq!(group.member_count, 3);
    let thread = group.thread_id;
    let question = send(
        store,
        guest,
        ServerConversationMessageTarget::Group {
            thread_id: thread.clone(),
        },
        "@Host Beichen report the tide",
        62,
    );
    let incoming = store.framework_ingress_batch(workspace).unwrap();
    let human = incoming.last().unwrap();
    assert_eq!(human.message.message_id, question.message.message_id);
    assert_eq!(human.author_kind, ServerConversationIngressAuthorKind::User);
    assert!(human.group && !human.local_owner);
    store
        .acknowledge_framework_ingress(workspace, human.message.workspace_event_sequence)
        .unwrap();

    let post = || {
        store
            .publish_framework_reply(
                workspace,
                &thread,
                "harbor-host",
                "@Guest A AI please confirm",
                NOW + 63,
            )
            .unwrap()
    };
    let host_id = post();
    assert_eq!(post(), host_id);
    let batch = pull(store, guest, source);
    assert_eq!(batch.deliveries.len(), 2);
    let first = &batch.deliveries[0];
    assert!(first.local_owner && first.group);
    assert_eq!(first.message.message_id, question.message.message_id);
    let request = &batch.deliveries[1];
    assert!(request.group && !request.local_owner);
    assert_eq!(
        request.author_kind,
        ServerConversationIngressAuthorKind::Bot
    );
    assert_eq!(request.message.author_member_id, host_actor);
    assert_eq!(request.message.message_id, host_id);
    assert_eq!(request.message.thread_sequence, 2);
    ack(
        store,
        guest,
        source,
        guest_actor,
        request.message.workspace_event_sequence,
        64,
    );
    let reply = publication(source, guest_actor, &thread, 65, "Confirmed");
    let response = publish(store, guest, &reply).0;
    assert_eq!(
        publish(store, guest, &reply).1,
        IdempotencyResultOrigin::Reused
    );

    let back = store.framework_ingress_batch(workspace).unwrap();
    assert_eq!(back.len(), 1);
    let answer = &back[0];
    assert!(answer.group && !answer.local_owner);
    assert_eq!(answer.author_kind, ServerConversationIngressAuthorKind::Bot);
    assert_eq!(answer.message.author_member_id, guest_actor);
    assert_eq!(answer.message.message_id, response.message_id);
    assert_eq!(answer.message.thread_id, thread);
    assert_eq!(answer.message.thread_sequence, 3);
    assert_eq!(answer.message.body_text, "Confirmed");
    store
        .acknowledge_framework_ingress(workspace, answer.message.workspace_event_sequence)
        .unwrap();
    assert!(store.framework_ingress_batch(workspace).unwrap().is_empty());
    assert!(pull(store, guest, source).deliveries.is_empty());
    assert!(
        pull(store, outsider, source)
            .deliveries
            .iter()
            .all(|d| d.message.thread_id != thread)
    );
    let read = |session| {
        store.messages(&ServerConversationMessagesRequest {
            session,
            thread_id: thread.clone(),
            before_thread_sequence: None,
            limit: 10,
            now_unix_ms: NOW + 1000,
        })
    };
    assert_eq!(read(guest.clone()).unwrap().messages.len(), 3);
    assert!(read(outsider.clone()).is_err());
    eprintln!(
        "named-group {thread}: human={} host={host_id} guest={}",
        human.message.message_id, response.message_id
    );
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn guest_ai_relay_auth_private_visibility_disable_and_replay_are_durable() {
    let temp = std::env::temp_dir().canonicalize().unwrap();
    let root = temp.join(format!(
        "yichen-guest-relay-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("PG runtime"));
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("g".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let workspace = "c".repeat(32);
        let database = WorkspaceDatabaseKey::new(workspace.clone()).unwrap();
        let target = DatabaseTarget::workspace(&database);
        catalog.ensure_workspace_database(&database).unwrap();
        catalog
            .apply_migrations(&target, &server_migration_set().unwrap())
            .unwrap();
        let owner_person = "a".repeat(64);
        let owner_device = "1".repeat(32);
        let server_id = "8".repeat(32);
        let server = PostgresServerStore::new(catalog.connect(&target).unwrap());
        server
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server_id.clone(),
                    display_name: "Guest relay regression".into(),
                    server_public_key: "d".repeat(64),
                    tls_certificate_sha256: "e".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: NOW,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: owner_person.clone(),
                    identity_public_key: "f".repeat(64),
                    device_id: owner_device.clone(),
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: NOW,
                },
            )
            .unwrap();
        server.activate(&workspace, NOW).unwrap();
        PostgresMembershipStore::new(server.into_client().unwrap())
            .ensure_owner_principal(&workspace, NOW)
            .unwrap();
        let sessions = PostgresSessionStore::new(catalog.connect(&target).unwrap());
        let authenticated = sessions
            .establish_owner_local(&workspace, &owner_person, &owner_device, NOW)
            .unwrap();
        let owner = ServerConversationSessionRequest {
            workspace_id: workspace.clone(),
            session_id: authenticated.session_id.clone(),
            member_id: authenticated.member_id.clone(),
            session_policy_generation: authenticated.policy_generation,
        };
        let mut client = catalog.connect(&target).unwrap();
        let mut guests = Vec::new();
        for (member, session, person, device) in [("3", "4", "5", "6"), ("7", "9", "b", "d")] {
            let guest = ServerConversationSessionRequest {
                workspace_id: workspace.clone(),
                session_id: session.repeat(32),
                member_id: member.repeat(32),
                session_policy_generation: authenticated.policy_generation,
            };
            let person = person.repeat(64);
            let device = device.repeat(32);
            let generation = authenticated.policy_generation as i64;
            client.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Guest','member','active','[]',$5,$6,$6,'member')",&[&guest.member_id,&workspace,&server_id,&person,&generation,&(NOW as i64)]).unwrap();
            client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms) VALUES($1,$2,$3,$4,'Guest device','desktop','allowed',$5)",&[&workspace,&guest.member_id,&device,&"e".repeat(64),&(NOW as i64)]).unwrap();
            client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,$7,'active',$8,$8,$9,$9)",&[&guest.session_id,&workspace,&server_id,&guest.member_id,&person,&device,&generation,&(NOW as i64),&((NOW+86_400_000) as i64)]).unwrap();
            guests.push(guest);
        }
        let a = &guests[0];
        let b = &guests[1];
        for session in [&owner, a, b] {
            sessions
                .install_session_capabilities(
                    &session.session_id,
                    &[
                        "conversation.read".into(),
                        "conversation.write".into(),
                        "pixel_room.presence".into(),
                    ],
                    NOW,
                )
                .unwrap();
        }
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.workspace_content_exports WHERE workspace_id=$1 AND content_id='server.conversation'", &[&workspace]).unwrap().get::<_, i64>(0), 0,
            "conversation is authorized by the existing page and immutable capabilities, not a new DB export");
        let connect = || {
            let mut connection = catalog.connect(&target).unwrap();
            connection
                .batch_execute("SET lock_timeout='5s'; SET statement_timeout='8s';")
                .unwrap();
            PostgresConversationStore::new(connection)
        };
        let store = connect();
        let old_public = send(
            &store,
            &owner,
            ServerConversationMessageTarget::PublicRoom,
            "Before guest opt-in",
            1,
        );
        let host_actor = store
            .synchronize_framework_actor(&workspace, "Host Beichen", None, NOW + 2)
            .unwrap();
        assert!(!host_actor.enabled);
        let source = "e".repeat(32);
        let register_a = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(10),
            source_workspace_id: source.clone(),
            display_name: "Guest A AI".into(),
            avatar_data_url: Some("data:image/png;base64,".to_owned() + &"a".repeat(32_600)),
            enabled: true,
        };
        let registration = register(&store, a, &register_a);
        assert_eq!(
            registration.watermark,
            old_public.message.workspace_event_sequence
        );
        let actor_a = registration.actor.actor_id;
        let mut register_b = register_a.clone();
        register_b.mutation_id = key(11);
        register_b.display_name = "Guest B AI".into();
        register_b.enabled = false;
        let actor_b = register(&store, b, &register_b).actor.actor_id;
        assert!(
            store
                .guest_ai_directory(
                    &owner,
                    &ServerConversationGuestAiDirectoryRequest {
                        after_actor_id: None,
                        limit: 32
                    },
                    NOW + 20
                )
                .unwrap()
                .actors
                .iter()
                .all(|actor| actor.actor_id != actor_b)
        );
        assert_eq!(
            store
                .guest_ai_pull(
                    b,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 20
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        register_b.mutation_id = key(14);
        register_b.enabled = true;
        assert_eq!(register(&store, b, &register_b).actor.actor_id, actor_b);
        assert_ne!(
            actor_a, actor_b,
            "the source ID is only a member-scoped namespace"
        );
        assert_ne!(actor_a, host_actor.actor_id);
        assert_eq!(
            store
                .register_guest_ai_idempotent(
                    a,
                    &register_a,
                    NOW + 20,
                    &grant("register", &register_a.mutation_id, &register_a),
                    NOW + 86_400_000
                )
                .unwrap()
                .1,
            IdempotencyResultOrigin::Reused
        );
        let counts = client.query_one("SELECT (SELECT count(*) FROM yichen_server.members WHERE workspace_id=$1),(SELECT member_id FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2)", &[&workspace,&actor_a]).unwrap();
        assert_eq!(counts.get::<_, i64>(0), 3);
        assert!(
            counts.get::<_, Option<String>>(1).is_none(),
            "AI identities never become members"
        );
        let different_source = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(12),
            source_workspace_id: "f".repeat(32),
            ..register_a.clone()
        };
        assert_eq!(
            store
                .register_guest_ai_idempotent(
                    a,
                    &different_source,
                    NOW + 20,
                    &grant("register", &different_source.mutation_id, &different_source),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "one authenticated member cannot create an unbounded actor namespace"
        );
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.conversation_guest_ai WHERE workspace_id=$1 AND owner_member_id=$2",
            &[&workspace, &a.member_id]).unwrap().get::<_, i64>(0), 1);
        let directory = store
            .directory(&ServerConversationDirectoryRequest {
                session: owner.clone(),
                after_member_id: None,
                limit: 100,
                now_unix_ms: NOW + 20,
            })
            .unwrap();
        let projected = directory
            .members
            .iter()
            .find(|member| member.member_id == actor_a)
            .unwrap();
        assert_eq!(projected.role_id, "guest_framework");
        assert!(!projected.is_self);
        let page = store
            .guest_ai_directory(
                &owner,
                &ServerConversationGuestAiDirectoryRequest {
                    after_actor_id: None,
                    limit: 32,
                },
                NOW + 20,
            )
            .unwrap();
        assert_eq!(
            page.actors.len(),
            1,
            "avatar-heavy pages must fit the wire budget"
        );
        assert!(serde_json::to_vec(&page).unwrap().len() < 64 * 1024);
        let next = store
            .guest_ai_directory(
                &owner,
                &ServerConversationGuestAiDirectoryRequest {
                    after_actor_id: page.next_after_actor_id.clone(),
                    limit: 32,
                },
                NOW + 20,
            )
            .unwrap();
        assert_eq!(next.actors.len(), 1);
        assert!(next.next_after_actor_id.is_none());
        assert_ne!(page.actors[0].actor_id, next.actors[0].actor_id);

        // A native owner session has no negotiated remote bearer grants.
        let local_session_id = key(400);
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json) SELECT $2,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json FROM yichen_server.short_sessions WHERE session_id=$1", &[&owner.session_id,&local_session_id]).unwrap();
        let local_owner = ServerConversationSessionRequest {
            session_id: local_session_id,
            ..owner.clone()
        };
        let guest_directory_request = ServerConversationGuestAiDirectoryRequest {
            after_actor_id: None,
            limit: 32,
        };
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(&local_owner, &guest_directory_request, NOW + 20)
                .unwrap(),
            page
        );
        assert_eq!(
            store
                .guest_ai_directory(&local_owner, &guest_directory_request, NOW + 20)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "local read authority never becomes a remote bearer grant"
        );
        assert_eq!(
            client
                .query_one(
                    "SELECT count(*) FROM yichen_server.session_capabilities WHERE session_id=$1",
                    &[&local_owner.session_id]
                )
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        client.execute("UPDATE yichen_server.members SET display_name='Native Owner',primary_role_id='core_administrator' WHERE workspace_id=$1 AND member_id=$2", &[&workspace,&a.member_id]).unwrap();
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(a, &guest_directory_request, NOW + 20)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "a role or display name does not establish native ownership"
        );
        client.execute("UPDATE yichen_server.members SET display_name='Guest',primary_role_id='member' WHERE workspace_id=$1 AND member_id=$2", &[&workspace,&a.member_id]).unwrap();
        let owner_other_device = key(401);
        let owner_other_session_id = key(402);
        client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms) VALUES($1,$2,$3,$4,'Other owner device','desktop','allowed',$5)", &[&workspace,&owner.member_id,&owner_other_device,&"e".repeat(64),&(NOW as i64)]).unwrap();
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json) SELECT $2,workspace_id,server_id,member_id,person_id,$3,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json FROM yichen_server.short_sessions WHERE session_id=$1", &[&owner.session_id,&owner_other_session_id,&owner_other_device]).unwrap();
        let wrong_owner_device = ServerConversationSessionRequest {
            session_id: owner_other_session_id,
            ..owner.clone()
        };
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(
                    &wrong_owner_device,
                    &guest_directory_request,
                    NOW + 20
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        client.execute("UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=$3 WHERE workspace_id=$1 AND member_id=$2 AND device_id=$4", &[&workspace,&owner.member_id,&((NOW+20) as i64),&owner_device]).unwrap();
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(&local_owner, &guest_directory_request, NOW + 20)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        client.execute("UPDATE yichen_server.member_devices SET status='allowed',revoked_at_unix_ms=NULL WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3", &[&workspace,&owner.member_id,&owner_device]).unwrap();
        client.execute("UPDATE yichen_server.workspaces SET state='provisioning',activated_at_unix_ms=NULL WHERE workspace_id=$1", &[&workspace]).unwrap();
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(&local_owner, &guest_directory_request, NOW + 20)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        client.execute("UPDATE yichen_server.workspaces SET state='active',activated_at_unix_ms=$2 WHERE workspace_id=$1", &[&workspace,&(NOW as i64)]).unwrap();
        client
            .execute(
                "UPDATE yichen_server.short_sessions SET state='expired' WHERE session_id=$1",
                &[&local_owner.session_id],
            )
            .unwrap();
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(&local_owner, &guest_directory_request, NOW + 20)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        client
            .execute(
                "UPDATE yichen_server.short_sessions SET state='active' WHERE session_id=$1",
                &[&local_owner.session_id],
            )
            .unwrap();
        assert_eq!(
            store
                .guest_ai_directory_for_local_host(&local_owner, &guest_directory_request, NOW + 20)
                .unwrap(),
            page
        );

        let coarse_status = ServerConversationGuestAiStatusRequest {
            mutation_id: key(300),
            source_workspace_id: source.clone(),
            actor_id: actor_a.clone(),
            phase: ServerConversationGuestAiStatusPhase::Thinking,
        };
        let status_grant = grant("status", &coarse_status.mutation_id, &coarse_status);
        let status_session_id = key(309);
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json) SELECT $2,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json FROM yichen_server.short_sessions WHERE session_id=$1", &[&a.session_id,&status_session_id]).unwrap();
        sessions
            .install_session_capabilities(
                &status_session_id,
                &["conversation.read".into(), "conversation.write".into()],
                NOW,
            )
            .unwrap();
        let conversation_only = ServerConversationSessionRequest {
            session_id: status_session_id,
            ..a.clone()
        };
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    &conversation_only,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "conversation authority alone cannot project pixel status"
        );
        client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=false WHERE workspace_id=$1 AND content_id='server.pixel_room'", &[&workspace]).unwrap();
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.pixel_room'", &[&workspace]).unwrap();
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "coarse status never initializes a new pixel companion"
        );
        let mut world: serde_json::Value = serde_json::from_str(include_str!(
            "../../../apps/yichen-desktop-ui/src/modules/pixel-room/world-template.json"
        ))
        .unwrap();
        world["ownerId"] = json!(owner_person);
        let published =
            PixelRoomPublishedWorld::new(&owner_person, &"b".repeat(32), 0, world.to_string())
                .unwrap();
        let home = &world["maps"][0];
        let placement = yichen_server::initial_pixel_room_beichen_position(
            &world,
            home["id"].as_str().unwrap(),
            serde_json::from_value(home["entry"].clone()).unwrap(),
            &[],
        )
        .unwrap();
        let pixel_session = ServerPixelRoomSessionRequest {
            workspace_id: workspace.clone(),
            session_id: a.session_id.clone(),
            member_id: a.member_id.clone(),
            session_policy_generation: a.session_policy_generation,
        };
        let pixel = PostgresPixelRoomStore::new(catalog.connect(&target).unwrap());
        let presence = ServerPixelRoomWorldPresenceUpdateRequest {
            session: pixel_session.clone(),
            mutation_id: key(302),
            actor_kind: ServerPixelRoomWorldActorKind::Beichen,
            beichen_placement_intent: Some(ServerPixelRoomBeichenPlacementIntent::Initial),
            view_id: key(303),
            presence: Some(placement.clone()),
            updated_at_unix_ms: NOW + 1000,
        };
        pixel
            .published_world_update_presence_idempotent(
                &presence,
                &grant("presence", &presence.mutation_id, &presence),
                NOW + 86_400_000,
                &published,
            )
            .unwrap();
        client.execute("INSERT INTO yichen_server.member_device_interactions(workspace_id,member_id,device_id,last_successful_interaction_at_unix_ms) SELECT workspace_id,member_id,device_id,$2 FROM yichen_server.short_sessions WHERE session_id=$1 ON CONFLICT(workspace_id,member_id,device_id) DO UPDATE SET last_successful_interaction_at_unix_ms=EXCLUDED.last_successful_interaction_at_unix_ms",
            &[&a.session_id, &((NOW + 1000) as i64)]).unwrap();
        let anchor_before: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'", &[&workspace, &a.member_id]).unwrap().get(0);
        let host_status_before: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_system_presence p WHERE workspace_id=$1 AND actor_id='beichen'", &[&workspace]).unwrap().get(0);
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap()
                .0
                .phase,
            ServerConversationGuestAiStatusPhase::Thinking
        );
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap()
                .1,
            IdempotencyResultOrigin::Reused
        );
        let qq_status = ServerConversationGuestAiStatusRequest {
            mutation_id: key(304),
            phase: ServerConversationGuestAiStatusPhase::Qq,
            ..coarse_status.clone()
        };
        store
            .update_guest_ai_status_idempotent(
                a,
                &qq_status,
                NOW + 1000,
                &grant("status", &qq_status.mutation_id, &qq_status),
                NOW + 86_400_000,
            )
            .unwrap();
        let status_spoof = ServerConversationGuestAiStatusRequest {
            mutation_id: key(305),
            actor_id: actor_b.clone(),
            ..coarse_status.clone()
        };
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &status_spoof,
                    NOW + 1000,
                    &grant("status", &status_spoof.mutation_id, &status_spoof),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let visible = ServerPixelRoomPresenceListRequest {
            session: pixel_session,
            now_unix_ms: NOW + 1001,
        };
        let projection = pixel
            .published_world_presences(&visible, &published)
            .unwrap();
        let companion = projection
            .actors
            .iter()
            .find(|actor| actor.actor_id == format!("beichen:{}", a.member_id))
            .unwrap();
        assert_eq!(companion.status_text, "正在聊QQ");
        assert_eq!(
            companion.action,
            Some(ServerPixelRoomWorldCharacterAction::Work)
        );
        assert_eq!(
            companion.position,
            ServerPixelRoomWorldPoint {
                column: serde_json::from_str::<serde_json::Value>(&anchor_before).unwrap()["column_index"].as_u64().unwrap() as u16,
                row: serde_json::from_str::<serde_json::Value>(&anchor_before).unwrap()["row_index"].as_u64().unwrap() as u16,
            }
        );
        assert_eq!(companion.updated_at_unix_ms, NOW + 1000);
        assert_eq!(projection.world_revision, 0);
        assert_eq!(client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'", &[&workspace, &a.member_id]).unwrap().get::<_, String>(0), anchor_before);
        assert_eq!(client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_system_presence p WHERE workspace_id=$1 AND actor_id='beichen'", &[&workspace]).unwrap().get::<_, String>(0), host_status_before);
        let owner_disabled = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(306),
            display_name: "Owner personal AI".into(),
            avatar_data_url: None,
            enabled: false,
            ..register_a.clone()
        };
        assert_eq!(
            store
                .register_guest_ai_idempotent(
                    &owner,
                    &owner_disabled,
                    NOW + 1000,
                    &grant("register", &owner_disabled.mutation_id, &owner_disabled),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "the source host cannot claim guest framework output"
        );
        let owner_enabled = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(307),
            enabled: true,
            ..owner_disabled
        };
        assert_eq!(
            store
                .register_guest_ai_idempotent(
                    &owner,
                    &owner_enabled,
                    NOW + 1000,
                    &grant("register", &owner_enabled.mutation_id, &owner_enabled),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .guest_ai_pull(
                    &owner,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 1000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        sessions
            .install_session_capabilities(
                &owner.session_id,
                &[
                    "conversation.read".into(),
                    "conversation.write".into(),
                    "pixel_room.presence".into(),
                ],
                NOW,
            )
            .unwrap();
        let owner_status = ServerConversationGuestAiStatusRequest {
            mutation_id: key(308),
            actor_id: actor_a.clone(),
            ..coarse_status.clone()
        };
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    &owner,
                    &owner_status,
                    NOW + 1000,
                    &grant("status", &owner_status.mutation_id, &owner_status),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "the host cannot impersonate a guest status actor"
        );
        let disconnected = ServerPixelRoomPresenceListRequest {
            now_unix_ms: NOW + 1000 + 20 * 60 * 1000 + 1,
            ..visible.clone()
        };
        assert!(
            !pixel
                .published_world_presences(&disconnected, &published)
                .unwrap()
                .actors
                .iter()
                .any(|actor| actor.member_id.as_deref() == Some(a.member_id.as_str())),
            "coarse phase does not extend workspace connectivity"
        );
        client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=false WHERE workspace_id=$1 AND content_id='server.pixel_room'", &[&workspace]).unwrap();
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "old status replay still needs the current pixel export"
        );
        client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.pixel_room'", &[&workspace]).unwrap();

        let public = send(
            &store,
            a,
            ServerConversationMessageTarget::PublicRoom,
            "Public user message",
            20,
        );
        let own_private = send(
            &store,
            a,
            ServerConversationMessageTarget::DirectMember {
                member_id: actor_a.clone(),
            },
            "Own private message",
            21,
        );
        let stranger_private = send(
            &store,
            &owner,
            ServerConversationMessageTarget::DirectMember {
                member_id: actor_a.clone(),
            },
            "Stranger private message",
            22,
        );
        let other_private = send(
            &store,
            b,
            ServerConversationMessageTarget::DirectMember {
                member_id: actor_b.clone(),
            },
            "Other AI private message",
            23,
        );
        let human_private = send(
            &store,
            &owner,
            ServerConversationMessageTarget::DirectMember {
                member_id: b.member_id.clone(),
            },
            "Human-only private message",
            24,
        );
        let mut group_members = vec![actor_a.clone(), owner.member_id.clone()];
        group_members.sort();
        let group_request = ServerConversationGroupCreateRequest {
            session: a.clone(),
            mutation_id: key(25),
            display_name: "A group".into(),
            member_ids: group_members,
            created_at_unix_ms: NOW + 25,
        };
        let group = store
            .create_group_idempotent(
                &group_request,
                &grant("group", &group_request.mutation_id, &group_request),
                NOW + 86_400_000,
            )
            .unwrap()
            .0;
        let group_message = send(
            &store,
            a,
            ServerConversationMessageTarget::Group {
                thread_id: group.thread_id.clone(),
            },
            "Group message",
            26,
        );
        assert!(
            store
                .framework_ingress_batch(&workspace)
                .unwrap()
                .is_empty(),
            "host opt-in is independent"
        );
        client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.beichen_chat'", &[&workspace]).unwrap();
        let host_reply_id = store
            .publish_framework_reply(
                &workspace,
                &public.thread.thread_id,
                "host-outbox-1",
                "Host bot public message",
                NOW + 27,
            )
            .unwrap();
        let batch = pull(&store, a, &source);
        assert_eq!(batch.watermark, registration.watermark);
        assert!(
            batch
                .deliveries
                .iter()
                .all(
                    |delivery| delivery.message.message_id != old_public.message.message_id
                        && delivery.message.thread_id != other_private.thread.thread_id
                        && delivery.message.thread_id != human_private.thread.thread_id
                )
        );
        assert!(
            batch
                .deliveries
                .iter()
                .any(
                    |delivery| delivery.message.thread_id == group_message.thread.thread_id
                        && delivery.group
                )
        );
        assert!(
            batch
                .deliveries
                .iter()
                .find(|delivery| delivery.message.message_id == own_private.message.message_id)
                .unwrap()
                .local_owner
        );
        assert!(
            !batch
                .deliveries
                .iter()
                .find(|delivery| delivery.message.message_id == stranger_private.message.message_id)
                .unwrap()
                .local_owner
        );
        assert_eq!(
            batch
                .deliveries
                .iter()
                .find(|delivery| delivery.message.message_id == host_reply_id)
                .unwrap()
                .author_kind,
            ServerConversationIngressAuthorKind::Bot
        );
        assert_eq!(
            pull(&store, a, &source),
            batch,
            "unacknowledged pulls are replayable"
        );
        let host_batch = store.framework_ingress_batch(&workspace).unwrap();
        assert!(host_batch.iter().all(|delivery| delivery.message.thread_id
            != own_private.thread.thread_id
            && delivery.message.thread_id != stranger_private.thread.thread_id
            && delivery.message.thread_id != other_private.thread.thread_id));
        let early = publication(
            &source,
            &actor_a,
            &public.thread.thread_id,
            30,
            "Unaccepted output",
        );
        assert_eq!(
            store
                .publish_guest_ai_idempotent(
                    a,
                    &early,
                    NOW + 1000,
                    &grant("publish", &early.mutation_id, &early),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let skip = ServerConversationGuestAiAckRequest {
            mutation_id: key(31),
            source_workspace_id: source.clone(),
            actor_id: actor_a.clone(),
            sequence: human_private.message.workspace_event_sequence,
        };
        assert_eq!(
            store
                .acknowledge_guest_ai_idempotent(
                    a,
                    &skip,
                    NOW + 1000,
                    &grant("ack", &skip.mutation_id, &skip),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let spoof = ServerConversationGuestAiAckRequest {
            actor_id: actor_b.clone(),
            ..skip.clone()
        };
        assert_eq!(
            store
                .acknowledge_guest_ai_idempotent(
                    a,
                    &spoof,
                    NOW + 1000,
                    &grant("ack", &spoof.mutation_id, &spoof),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .guest_ai_pull(
                    a,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: "f".repeat(32)
                    },
                    NOW + 1000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let another_device = "0".repeat(32);
        let another_session = "0".repeat(31) + "1";
        client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms) VALUES($1,$2,$3,$4,'Other device','desktop','allowed',$5)",&[&workspace,&a.member_id,&another_device,&"e".repeat(64),&(NOW as i64)]).unwrap();
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json) SELECT $2,workspace_id,server_id,member_id,person_id,$3,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms,account_authorization_json FROM yichen_server.short_sessions WHERE session_id=$1",&[&a.session_id,&another_session,&another_device]).unwrap();
        sessions
            .install_session_capabilities(
                &another_session,
                &[
                    "conversation.read".into(),
                    "conversation.write".into(),
                    "pixel_room.presence".into(),
                ],
                NOW,
            )
            .unwrap();
        let foreign_device = ServerConversationSessionRequest {
            session_id: another_session,
            ..a.clone()
        };
        assert_eq!(
            store
                .guest_ai_pull(
                    &foreign_device,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 1000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let takeover = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(32),
            ..register_a.clone()
        };
        assert_eq!(
            store
                .register_guest_ai_idempotent(
                    &foreign_device,
                    &takeover,
                    NOW + 1000,
                    &grant("register", &takeover.mutation_id, &takeover),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .acknowledge_guest_ai_idempotent(
                    &foreign_device,
                    &skip,
                    NOW + 1000,
                    &grant("ack", &skip.mutation_id, &skip),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .publish_guest_ai_idempotent(
                    &foreign_device,
                    &early,
                    NOW + 1000,
                    &grant("publish", &early.mutation_id, &early),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    &foreign_device,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );

        ack(
            &store,
            a,
            &source,
            &actor_a,
            public.message.workspace_event_sequence,
            40,
        );
        let public_output = publication(
            &source,
            &actor_a,
            &public.thread.thread_id,
            41,
            "Guest bot public reply",
        );
        let published_public = publish(&store, a, &public_output).0;
        let still_unaccepted = publication(
            &source,
            &actor_a,
            &own_private.thread.thread_id,
            42,
            "Private thread not ACKed",
        );
        assert_eq!(
            store
                .publish_guest_ai_idempotent(
                    a,
                    &still_unaccepted,
                    NOW + 1000,
                    &grant("publish", &still_unaccepted.mutation_id, &still_unaccepted),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let remaining = pull(&store, a, &source);
        assert!(
            remaining
                .deliveries
                .iter()
                .all(|delivery| delivery.message.message_id != published_public.message_id)
        );
        ack(
            &store,
            a,
            &source,
            &actor_a,
            remaining
                .deliveries
                .last()
                .unwrap()
                .message
                .workspace_event_sequence,
            43,
        );
        let group_output =
            publication(&source, &actor_a, &group.thread_id, 44, "Guest group reply");
        publish(&store, a, &group_output);
        let dissolve = ServerConversationGroupDissolveRequest {
            session: a.clone(),
            mutation_id: key(45),
            thread_id: group.thread_id.clone(),
            dissolved_at_unix_ms: NOW + 1000,
        };
        store
            .dissolve_group_idempotent(
                &dissolve,
                yichen_server::ServerConversationGroupAuthority::Creator,
                &grant("dissolve", &dissolve.mutation_id, &dissolve),
                NOW + 86_400_000,
            )
            .unwrap();
        let dissolved_reply = ServerConversationGuestAiPublishRequest {
            mutation_id: key(46),
            publication_id: "dissolved-reply".into(),
            ..group_output
        };
        assert_eq!(
            store
                .publish_guest_ai_idempotent(
                    a,
                    &dissolved_reply,
                    NOW + 1000,
                    &grant("publish", &dissolved_reply.mutation_id, &dissolved_reply),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let disable = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(47),
            enabled: false,
            ..register_a.clone()
        };
        assert!(!register(&store, a, &disable).actor.enabled);
        assert_eq!(
            store
                .guest_ai_pull(
                    a,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 1000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert!(
            !store
                .directory(&ServerConversationDirectoryRequest {
                    session: owner.clone(),
                    after_member_id: None,
                    limit: 100,
                    now_unix_ms: NOW + 1000
                })
                .unwrap()
                .members
                .iter()
                .any(|member| member.member_id == actor_a)
        );
        assert!(
            !store
                .guest_ai_directory(
                    &owner,
                    &ServerConversationGuestAiDirectoryRequest {
                        after_actor_id: None,
                        limit: 32
                    },
                    NOW + 1000
                )
                .unwrap()
                .actors
                .iter()
                .any(|actor| actor.actor_id == actor_a)
        );
        assert_eq!(
            store
                .update_guest_ai_status_idempotent(
                    a,
                    &coarse_status,
                    NOW + 1000,
                    &status_grant,
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "disable also blocks old status replay and clears its separate projection"
        );
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.conversation_guest_ai_status WHERE workspace_id=$1 AND actor_id=$2", &[&workspace,&actor_a]).unwrap().get::<_, i64>(0), 0);
        let private_output = publication(
            &source,
            &actor_a,
            &own_private.thread.thread_id,
            48,
            "Accepted private reply after disable",
        );
        let private_published = publish(&store, a, &private_output).0;
        assert_eq!(
            publish(&store, a, &private_output),
            (private_published.clone(), IdempotencyResultOrigin::Reused)
        );
        let history = store
            .messages(&ServerConversationMessagesRequest {
                session: a.clone(),
                thread_id: own_private.thread.thread_id.clone(),
                before_thread_sequence: None,
                limit: 100,
                now_unix_ms: NOW + 1000,
            })
            .unwrap();
        let output = history
            .messages
            .iter()
            .find(|message| message.message_id == private_published.message_id)
            .unwrap();
        assert_eq!(output.author_member_id, actor_a);
        assert_eq!(output.author_role_id, "guest_framework");
        assert_eq!(output.author_role_kind, ServerRoleKind::Custom);
        assert_eq!(output.author_display_name, "Guest A AI");
        assert!(
            store
                .framework_ingress_batch(&workspace)
                .unwrap()
                .iter()
                .all(|delivery| delivery.message.thread_id != own_private.thread.thread_id)
        );
        let host_public_output = store
            .framework_ingress_batch(&workspace)
            .unwrap()
            .into_iter()
            .find(|delivery| delivery.message.message_id == published_public.message_id)
            .unwrap();
        assert_eq!(
            host_public_output.author_kind,
            ServerConversationIngressAuthorKind::Bot
        );
        assert!(!host_public_output.local_owner);
        let batch_b = pull(&store, b, &source);
        let bot_to_bot_public = batch_b
            .deliveries
            .iter()
            .find(|delivery| delivery.message.message_id == published_public.message_id)
            .unwrap();
        assert_eq!(
            bot_to_bot_public.author_kind,
            ServerConversationIngressAuthorKind::Bot,
            "public AI messages are not human-only filtered"
        );
        assert!(
            batch_b
                .deliveries
                .iter()
                .all(
                    |delivery| delivery.message.thread_id != own_private.thread.thread_id
                        && delivery.message.thread_id != stranger_private.thread.thread_id
                        && delivery.message.thread_id != group.thread_id
                )
        );
        ack(
            &store,
            b,
            &source,
            &actor_b,
            batch_b
                .deliveries
                .last()
                .unwrap()
                .message
                .workspace_event_sequence,
            49,
        );
        let b_output = publication(
            &source,
            &actor_b,
            &public.thread.thread_id,
            50,
            "Guest B public reply",
        );
        let b_published = publish(&store, b, &b_output).0;
        assert!(
            pull(&store, b, &source)
                .deliveries
                .iter()
                .all(|delivery| delivery.message.message_id != b_published.message_id)
        );
        drop(store);
        let restarted = connect();
        assert_eq!(
            publish(&restarted, a, &private_output).0,
            private_published,
            "restart preserves remote mutation replay"
        );
        let publication_retry = ServerConversationGuestAiPublishRequest {
            mutation_id: key(51),
            ..private_output.clone()
        };
        assert_eq!(
            publish(&restarted, a, &publication_retry).0,
            private_published,
            "outbox publication deduplicates across mutation keys"
        );
        let content_conflict = ServerConversationGuestAiPublishRequest {
            mutation_id: key(52),
            text: "Different content".into(),
            ..private_output.clone()
        };
        assert_eq!(
            restarted
                .publish_guest_ai_idempotent(
                    a,
                    &content_conflict,
                    NOW + 1000,
                    &grant("publish", &content_conflict.mutation_id, &content_conflict),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::IdempotencyConflict
        );
        let destination_conflict = ServerConversationGuestAiPublishRequest {
            mutation_id: key(53),
            conversation_id: public.thread.thread_id.clone(),
            ..private_output.clone()
        };
        assert_eq!(
            restarted
                .publish_guest_ai_idempotent(
                    a,
                    &destination_conflict,
                    NOW + 1000,
                    &grant(
                        "publish",
                        &destination_conflict.mutation_id,
                        &destination_conflict
                    ),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::IdempotencyConflict
        );
        let off_message = send(
            &restarted,
            &owner,
            ServerConversationMessageTarget::PublicRoom,
            "While guest AI disabled",
            54,
        );
        let enable = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(55),
            enabled: true,
            ..register_a.clone()
        };
        let enabled = register(&restarted, a, &enable);
        assert_eq!(enabled.actor.actor_id, actor_a);
        assert_eq!(
            enabled.watermark,
            off_message.message.workspace_event_sequence
        );
        assert!(
            pull(&restarted, a, &source).deliveries.is_empty(),
            "opt-in does not backfill the disabled period"
        );
        let current = send(
            &restarted,
            &owner,
            ServerConversationMessageTarget::PublicRoom,
            "After re-enable",
            56,
        );
        let same_enable = ServerConversationGuestAiRegisterRequest {
            mutation_id: key(57),
            ..enable
        };
        assert_eq!(
            register(&restarted, a, &same_enable).watermark,
            enabled.watermark,
            "enabled re-registration does not reset the cursor"
        );
        assert_eq!(
            pull(&restarted, a, &source).deliveries[0]
                .message
                .message_id,
            current.message.message_id
        );
        ack(
            &restarted,
            a,
            &source,
            &actor_a,
            current.message.workspace_event_sequence,
            58,
        );

        // Even imported legacy evidence cannot create a new private AI-to-AI path.
        let ai_thread = "f".repeat(32);
        let (low, high) = if actor_a < host_actor.actor_id {
            (&actor_a, &host_actor.actor_id)
        } else {
            (&host_actor.actor_id, &actor_a)
        };
        client.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,direct_member_low_id,direct_member_high_id,created_at_unix_ms,updated_at_unix_ms) VALUES($1,$2,'direct',$3,$4,$5,$5)", &[&ai_thread,&workspace,&low,&high,&(NOW as i64)]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_guest_ai_accepted_threads(workspace_id,actor_id,thread_id,accepted_workspace_event_sequence) VALUES($1,$2,$3,1)",&[&workspace,&actor_a,&ai_thread]).unwrap();
        let forbidden_ai_private =
            publication(&source, &actor_a, &ai_thread, 59, "No private AI graph");
        assert_eq!(
            restarted
                .publish_guest_ai_idempotent(
                    a,
                    &forbidden_ai_private,
                    NOW + 1000,
                    &grant(
                        "publish",
                        &forbidden_ai_private.mutation_id,
                        &forbidden_ai_private
                    ),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let hidden_ai_message = restarted
            .publish_framework_reply(
                &workspace,
                &ai_thread,
                "legacy-ai-private",
                "Legacy bot private message",
                NOW + 60,
            )
            .unwrap();
        assert!(
            pull(&restarted, a, &source)
                .deliveries
                .iter()
                .all(|delivery| delivery.message.message_id != hidden_ai_message)
        );

        named_group_exchange(&restarted, a, b, &source, &host_actor.actor_id, &actor_a);

        // Large batches trim only returned rows; the next pull cannot lose tail messages.
        for id in 100..138 {
            send(
                &restarted,
                &owner,
                ServerConversationMessageTarget::PublicRoom,
                &"x".repeat(4000),
                id,
            );
        }
        let mut count = 0;
        loop {
            let large = pull(&restarted, a, &source);
            if large.deliveries.is_empty() {
                break;
            }
            assert!(large.deliveries.len() <= 32);
            assert!(serde_json::to_vec(&large).unwrap().len() < 64 * 1024);
            count += large.deliveries.len();
            ack(
                &restarted,
                a,
                &source,
                &actor_a,
                large
                    .deliveries
                    .last()
                    .unwrap()
                    .message
                    .workspace_event_sequence,
                200 + count as u64,
            );
        }
        assert_eq!(count, 38);

        // Repeated private deliveries must update an already accepted thread.
        let mut private_reply_ids = Vec::new();
        for id in [500, 503] {
            let input = send(
                &restarted,
                &owner,
                ServerConversationMessageTarget::DirectMember {
                    member_id: actor_a.clone(),
                },
                "Another native-owner private input",
                id,
            );
            assert_eq!(input.thread.thread_id, stranger_private.thread.thread_id);
            let batch = pull(&restarted, a, &source);
            assert_eq!(batch.deliveries.len(), 1);
            let delivered = &batch.deliveries[0];
            assert_eq!(delivered.message.message_id, input.message.message_id);
            assert_eq!(
                delivered.author_kind,
                ServerConversationIngressAuthorKind::User
            );
            assert!(!delivered.group);
            assert!(!delivered.local_owner);
            let accepted = ack(
                &restarted,
                a,
                &source,
                &actor_a,
                input.message.workspace_event_sequence,
                id + 1,
            );
            assert_eq!(accepted.watermark, input.message.workspace_event_sequence);
            assert_eq!(
                client.query_one("SELECT accepted_workspace_event_sequence FROM yichen_server.conversation_guest_ai_accepted_threads WHERE workspace_id=$1 AND actor_id=$2 AND thread_id=$3", &[&workspace,&actor_a,&input.thread.thread_id]).unwrap().get::<_, i64>(0),
                input.message.workspace_event_sequence as i64
            );
            let reply = publication(
                &source,
                &actor_a,
                &input.thread.thread_id,
                id + 2,
                "Another private guest reply",
            );
            let published = publish(&restarted, a, &reply).0;
            assert_eq!(
                client.query_one("SELECT message_id FROM yichen_server.conversation_guest_ai_reply_receipts WHERE workspace_id=$1 AND actor_id=$2 AND publication_id=$3", &[&workspace,&actor_a,&reply.publication_id]).unwrap().get::<_, String>(0),
                published.message_id
            );
            private_reply_ids.push(published.message_id);
            assert!(pull(&restarted, a, &source).deliveries.is_empty());
        }
        let private_history = restarted
            .messages(&ServerConversationMessagesRequest {
                session: owner.clone(),
                thread_id: stranger_private.thread.thread_id.clone(),
                before_thread_sequence: None,
                limit: 100,
                now_unix_ms: NOW + 1000,
            })
            .unwrap();
        assert_eq!(
            private_history
                .messages
                .iter()
                .filter(|message| private_reply_ids.contains(&message.message_id))
                .count(),
            2
        );
        assert!(
            restarted
                .framework_ingress_batch(&workspace)
                .unwrap()
                .iter()
                .all(|delivery| delivery.message.thread_id != stranger_private.thread.thread_id)
        );

        guest_media_scenario::run(&restarted,&mut client,&owner,a,b,&source,&actor_a,&server_id);
        guest_publication_parts_scenario::run(
            &restarted, &connect(), &owner, a, b, &source, [&actor_a, &actor_b],
            &stranger_private.thread.thread_id, &server_id,
        );

        let foreign_member = ServerConversationSessionRequest {
            member_id: b.member_id.clone(),
            ..a.clone()
        };
        assert!(
            restarted
                .guest_ai_pull(
                    &foreign_member,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 1000
                )
                .is_err()
        );
        client.execute("UPDATE yichen_server.session_capabilities SET capabilities_json='[\"conversation.read\"]' WHERE session_id=$1", &[&a.session_id]).unwrap();
        assert_eq!(
            restarted
                .publish_guest_ai_idempotent(
                    a,
                    &private_output,
                    NOW + 1000,
                    &grant("publish", &private_output.mutation_id, &private_output),
                    NOW + 86_400_000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "completed replay still requires current write authority"
        );
        client.execute("UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=$3 WHERE workspace_id=$1 AND member_id=$2", &[&workspace,&b.member_id,&((NOW+1000) as i64)]).unwrap();
        assert_eq!(
            restarted
                .guest_ai_pull(
                    b,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 1000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        client
            .execute(
                "DELETE FROM yichen_server.session_capabilities WHERE session_id=$1",
                &[&a.session_id],
            )
            .unwrap();
        assert_eq!(
            restarted
                .guest_ai_pull(
                    a,
                    &ServerConversationGuestAiPullRequest {
                        source_workspace_id: source.clone()
                    },
                    NOW + 1000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied,
            "host Beichen export cannot bypass missing current conversation authority"
        );
    }));
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    assert_eq!(root.parent(), Some(temp.as_path()));
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("yichen-guest-relay-")
    );
    fs::remove_dir_all(root).unwrap();
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
