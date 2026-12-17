use base64ct::{Base64UrlUnpadded, Encoding};
use postgres::Client;
use std::{collections::BTreeMap, fs, path::PathBuf, sync::Mutex};
use yichen_contracts::{
    IdempotencyContext, REMOTE_PROTOCOL_SUPPORT, RemoteHandshakeHello, RemoteHandshakeIntent,
    ServerAccountAuthentication, ServerAccountRegistration, ServerConversationDirectoryRequest, ServerConversationMessageSendRequest,
    ServerConversationMessageTarget, ServerConversationSessionRequest,
    ServerConversationThreadListRequest, ServerMemberReviewRequest, ServerRegistrationAnswer,
    ServerRegistrationApplication, ServerRegistrationApplicationClaims, ServerRegistrationDeviceType,
    ServerRegistrationPolicyUpdateRequest, TraceContext, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    default_server_registration_fields,
};
use yichen_identity::{
    DeviceRegistrationService, DeviceType, FormalIdentityPackageService, IdentityCrypto,
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError, ProtectedSecretStoreErrorKind,
    RegisteredDevice, SecretBytes, SecretInput, SignatureDomain, SigningKeyHandle, UnlockedFormalIdentity,
};
use yichen_interconnect::{
    RemoteChallengeService, create_device_challenge_proof,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PostgresConversationStore, PostgresMembershipStore, PostgresServerStore,
    PostgresRegistrationStore, PostgresServerAccountStore, PostgresServerWorkspacePageStore,
    PostgresSessionStore, RegistrationRateLimiter, ServerConversationErrorKind, ServerMembershipService,
    ServerOwnerRecord, ServerRegistrationGateway, ServerSessionService,
    ServerWorkspaceRecord, ServerWorkspaceState, server_migration_set,
};

#[path = "fixtures/legacy_threads.rs"]
mod legacy_threads;

#[derive(Default)]
struct MemorySecrets(Mutex<BTreeMap<String, Vec<u8>>>);

impl ProtectedSecretStore for MemorySecrets {
    fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().expect("test secrets");
        if values.contains_key(reference.as_str()) {
            return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists));
        }
        values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        let bytes = self.0.lock().expect("test secrets").get(reference.as_str()).cloned()
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))?;
        SecretBytes::from_bytes(bytes).map_err(|_| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().expect("test secrets").remove(reference.as_str());
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn register_same_person_account(
    registration: &PostgresRegistrationStore,
    membership: &PostgresMembershipStore,
    signing_key: &SigningKeyHandle,
    owner: &ServerOwnerRecord,
    identity: &UnlockedFormalIdentity,
    device: &RegisteredDevice,
) -> String {
    let policy = registration.configure_registration_policy(&ServerRegistrationPolicyUpdateRequest {
        workspace_id: owner.workspace_id.clone(), actor_person_id: owner.person_id.clone(),
        actor_device_id: owner.device_id.clone(), expected_revision: 1, password_required: false,
        fields: default_server_registration_fields(), updated_at_unix_ms: 3,
    }).expect("normal owner configures isolated registration");
    let account = ServerAccountRegistration { account_name: "ordinary-owner-person".into(),
        password: yichen_contracts::RemoteRegistrationSecret::new("inert-test-account-password").unwrap() };
    let claims = ServerRegistrationApplicationClaims {
        schema_version: yichen_contracts::SERVER_REGISTRATION_SCHEMA_VERSION, account_name: Some(account.account_name.clone()),
        application_nonce: "a1".repeat(16), server_id: "b".repeat(32), workspace_id: owner.workspace_id.clone(),
        person_id: owner.person_id.clone(), identity_public_key: owner.identity_public_key.clone(),
        display_name: identity.identity().display_name().to_owned(), device_id: owner.device_id.clone(),
        device_public_key: owner.device_public_key.clone(), device_name: device.license().device_name().to_owned(),
        device_type: ServerRegistrationDeviceType::Desktop,
        device_license_base64: Base64UrlUnpadded::encode_string(&device.license().to_bytes().unwrap()),
        client_note: None, registration_policy_revision: Some(policy.revision),
        answers: vec![
            ServerRegistrationAnswer { field_id: yichen_contracts::SERVER_REGISTRATION_REASON_FIELD_ID.into(), value: "Ordinary account for the same native person".into() },
            ServerRegistrationAnswer { field_id: yichen_contracts::SERVER_REGISTRATION_NICKNAME_FIELD_ID.into(), value: identity.identity().display_name().to_owned() },
        ], submitted_at_unix_ms: 4, expires_at_unix_ms: 10_000,
    };
    let application = ServerRegistrationApplication {
        signature: hex(identity.sign_root(&SignatureDomain::new("server.registration").unwrap(),
            &serde_json::to_vec(&claims).unwrap()).as_bytes()), claims,
    };
    let limiter = RegistrationRateLimiter::default();
    let submitted = ServerRegistrationGateway::new(registration, &limiter)
        .submit_with_account("same-owner-person", None, &application, &account, 5).expect("signed account registration");
    let card = ServerMembershipService::new(membership, signing_key).approve(&ServerMemberReviewRequest {
        application_id: submitted.application_id.unwrap(), reviewer_person_id: owner.person_id.clone(),
        reviewer_device_id: owner.device_id.clone(), approve: true, primary_role_id: "member".into(),
        group_ids: vec![yichen_contracts::SERVER_POLICY_DEFAULT_GROUP_ID.into()],
        decided_at_unix_ms: 6, member_card_expires_at_unix_ms: 10_000,
    }).expect("same person is approved as an ordinary account, not reused as owner");
    assert!(card.claims.account_authorization.is_some());
    assert_eq!(card.claims.person_id, owner.person_id);
    assert_eq!(card.claims.member_id, submitted.account_grant.unwrap().member_id);
    assert_eq!(card.claims.member_id.len(), 32);
    assert_ne!(card.claims.member_id, owner.workspace_id);
    card.claims.member_id
}

fn account_session(
    accounts: &PostgresServerAccountStore,
    sessions: &PostgresSessionStore,
    signing_key: &SigningKeyHandle,
    owner: &ServerOwnerRecord,
    device: &RegisteredDevice,
) -> ServerConversationSessionRequest {
    let hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT, trace: TraceContext::root("a2".repeat(16), "a2".repeat(8)).unwrap(),
        handshake_id: "a3".repeat(16), target_workspace_id: owner.workspace_id.clone(), person_id: owner.person_id.clone(),
        device_id: owner.device_id.clone(), intent: RemoteHandshakeIntent::MemberAuthentication,
        requested_capabilities: vec!["workspace.page.read".into()], client_nonce: "a4".repeat(32), client_time_unix_ms: 302,
    };
    let mut challenges = RemoteChallengeService::new();
    let challenge = challenges.issue(&hello, &"b".repeat(32), &owner.workspace_id, 302, 30_000).unwrap();
    let proof = create_device_challenge_proof(&hello, &challenge, device, 302).unwrap();
    let mut service = ServerSessionService::new(sessions, &mut challenges);
    let verified = service.verify_handshake(&hello, &challenge, &proof, device.license(), 302).unwrap();
    let login = accounts.authenticate(&verified, &ServerAccountAuthentication::Password {
        account_name: "ordinary-owner-person".into(),
        password: yichen_contracts::RemoteRegistrationSecret::new("inert-test-account-password").unwrap(),
    }, signing_key, 302).expect("normal account login, even for the same person and device");
    let session = service.establish_verified(verified, &login.member_card, 302).unwrap();
    ServerConversationSessionRequest { workspace_id: owner.workspace_id.clone(), session_id: session.session_id,
        member_id: session.member_id, session_policy_generation: session.policy_generation }
}

fn seed_message(
    client: &mut Client,
    workspace: &str,
    thread: &str,
    member: &str,
    time: i64,
) -> u64 {
    let sequence: i64 = client.query_one("UPDATE yichen_server.conversation_workspace_sequences
        SET last_event_sequence = last_event_sequence + 1 WHERE workspace_id = $1 RETURNING last_event_sequence",
        &[&workspace]).expect("sequence").get(0);
    let thread_sequence: i64 = client.query_one("UPDATE yichen_server.conversation_threads
        SET latest_thread_sequence = latest_thread_sequence + 1, latest_workspace_event_sequence = $2,
            updated_at_unix_ms = $3 WHERE thread_id = $1 RETURNING latest_thread_sequence",
        &[&thread, &sequence, &time]).expect("thread sequence").get(0);
    client
        .execute(
            "INSERT INTO yichen_server.conversation_messages (
        message_id, workspace_id, thread_id, author_member_id, author_display_name,
        author_role_id, author_role_label, author_role_kind, body_text, thread_sequence,
        workspace_event_sequence, created_at_unix_ms
        ) VALUES ($1,$2,$3,$4,'Human','member','Member','member','hello',$5,$6,$7)",
            &[
                &format!("{sequence:032x}"),
                &workspace,
                &thread,
                &member,
                &thread_sequence,
                &sequence,
                &time,
            ],
        )
        .expect("human message");
    sequence as u64
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn framework_capture_and_delivery_preserve_scope_and_existing_lifecycle() {
    run_framework_scenario(false);
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn framework_upgrade_preserves_existing_members_and_conversations() {
    run_framework_scenario(true);
}

fn run_framework_scenario(upgrade: bool) {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root = std::env::temp_dir().join(format!(
        "yichen-framework-test-{}-{upgrade}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("f".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().expect("catalog");
        let workspace = "a".repeat(32);
        let key = WorkspaceDatabaseKey::new(workspace.clone()).expect("database key");
        let target = DatabaseTarget::workspace(&key);
        catalog.ensure_workspace_database(&key).expect("database");
        let migrations = server_migration_set().expect("migrations");
        let initial = if upgrade {
            MigrationSet::new(
                migrations.module().clone(),
                migrations.migrations()[..18].to_vec(),
            )
            .expect("pre-Framework schema")
        } else {
            migrations.clone()
        };
        catalog
            .apply_migrations(&target, &initial)
            .expect("migrate");
        let store = PostgresServerStore::new(catalog.connect(&target).expect("connect"));
        let secrets = MemorySecrets::default();
        let mut creation = FormalIdentityPackageService::new().create_at_path(&root.join("owner.yid"),
            "framework-owner", "Framework owner", &SecretInput::from_utf8("inert-framework-owner-password".into()).unwrap(), 1).unwrap();
        creation.confirm_backup();
        let identity = creation.into_unlocked().unwrap();
        let device = DeviceRegistrationService::new(&secrets).register_current_device(&root.join("owner.ydevice"),
            &identity, "Framework owner device", DeviceType::Desktop, 1).unwrap();
        let owner = ServerOwnerRecord { workspace_id: workspace.clone(),
            person_id: identity.identity().person_id().as_str().to_owned(),
            identity_public_key: hex(identity.identity().identity_public_key().as_bytes()),
            device_id: device.license().device_id().as_str().to_owned(),
            device_public_key: hex(device.license().device_public_key().as_bytes()), bound_at_unix_ms: 1 };
        let signing_key = IdentityCrypto::new().generate_signing_key().unwrap();
        store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: "b".repeat(32),
                    display_name: "Test".into(),
                    server_public_key: hex(signing_key.public_key().as_bytes()),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &owner,
            )
            .expect("prepare");
        store.activate(&workspace, 2).expect("activate");
        let mut client = store.into_client().expect("client");
        let human = "3".repeat(32);
        let other = "4".repeat(32);
        for (id, person) in [(&human, "3".repeat(64)), (&other, "4".repeat(64))] {
            client
                .execute(
                    "INSERT INTO yichen_server.members (member_id, workspace_id, server_id,
                person_id, display_name, role, status, group_ids_json, policy_generation,
                created_at_unix_ms, updated_at_unix_ms, primary_role_id)
                VALUES ($1,$2,$3,$4,'Human','member','active','[]',1,2,2,'member')",
                    &[&id, &workspace, &"b".repeat(32), &person],
                )
                .expect("member");
        }
        let public = "5".repeat(32);
        client.execute("INSERT INTO yichen_server.conversation_workspace_sequences (workspace_id) VALUES ($1)
            ON CONFLICT DO NOTHING", &[&workspace]).expect("sequences");
        client.execute("INSERT INTO yichen_server.conversation_threads (thread_id,workspace_id,thread_kind,
            created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,'public_room',2,2)", &[&public,&workspace]).expect("public");
        let before_enable = seed_message(&mut client, &workspace, &public, &human, 10);
        let unrelated = "7".repeat(32);
        if upgrade {
            client.execute("INSERT INTO yichen_server.conversation_threads (thread_id,workspace_id,thread_kind,
                direct_member_low_id,direct_member_high_id,created_at_unix_ms,updated_at_unix_ms)
                VALUES ($1,$2,'direct',$3,$4,11,11)", &[&unrelated,&workspace,&human,&other]).expect("legacy private thread");
            seed_message(&mut client, &workspace, &unrelated, &other, 12);
            client
                .execute(
                    "UPDATE yichen_server.workspace_content_exports SET enabled = true
                WHERE workspace_id = $1 AND content_id = 'server.beichen_chat'",
                    &[&workspace],
                )
                .expect("legacy inert export");
            let snapshot = |client: &mut Client, table: &str| -> String {
                // Compare original values separately from the new metadata checked below.
                let row = match table {
                    "members" => "(to_jsonb(t) - 'account_managed')",
                    "conversation_messages" => "(to_jsonb(t) - ARRAY[
                        'author_kind', 'author_native_principal_id', 'author_source_device_id',
                        'author_source_workspace_id', 'author_avatar_data_url', 'pdi_author_origin_json'])",
                    _ => "to_jsonb(t)",
                };
                client
                    .query_one(
                        &format!(
                            "SELECT jsonb_agg({row} ORDER BY {row}::text)::text
                    FROM yichen_server.{table} t"
                        ),
                        &[],
                    )
                    .expect("snapshot")
                    .get(0)
            };
            let old_members = snapshot(&mut client, "members");
            let old_messages = snapshot(&mut client, "conversation_messages");
            let old_threads = snapshot(&mut client, "conversation_threads");
            catalog
                .apply_migrations(&target, &migrations)
                .expect("upgrade existing workspace");
            assert_eq!(snapshot(&mut client, "members"), old_members);
            assert_eq!(
                client.query_one(
                    "SELECT count(*) FROM yichen_server.members WHERE account_managed IS DISTINCT FROM false",
                    &[],
                ).expect("legacy members remain unmanaged").get::<_, i64>(0),
                0,
            );
            assert_eq!(snapshot(&mut client, "conversation_messages"), old_messages);
            assert_eq!(
                client.query_one(
                    "SELECT count(*) FROM yichen_server.conversation_messages
                     WHERE author_kind IS DISTINCT FROM 'human'
                        OR author_native_principal_id IS NOT NULL
                        OR author_source_device_id IS NOT NULL
                        OR author_source_workspace_id IS NOT NULL
                        OR author_avatar_data_url IS NOT NULL
                        OR pdi_author_origin_json IS NOT NULL",
                    &[],
                ).expect("legacy human messages gain no native source or relay authority").get::<_, i64>(0),
                0,
            );
            legacy_threads::assert_session_upgrade(
                &old_threads,
                &snapshot(&mut client, "conversation_threads"),
            );
            assert_eq!(
                client
                    .query_one(
                        "SELECT count(*) FROM yichen_server.members m
                LEFT JOIN yichen_server.conversation_actors a ON a.workspace_id=m.workspace_id
                  AND a.actor_id=m.member_id AND a.member_id=m.member_id
                WHERE a.actor_id IS NULL",
                        &[]
                    )
                    .expect("human actor backfill")
                    .get::<_, i64>(0),
                0
            );
            assert!(
                client
                    .execute(
                        "DELETE FROM yichen_server.members WHERE member_id=$1",
                        &[&human]
                    )
                    .is_err(),
                "legacy history still prevents deleting its human participant"
            );
        }
        let conversation =
            PostgresConversationStore::new(catalog.connect(&target).expect("conversation"));
        assert!(
            !conversation
                .framework_is_configured(&workspace)
                .expect("disabled default")
        );
        let pages = PostgresServerWorkspacePageStore::new(catalog.connect(&target).expect("pages"));
        let members = PostgresMembershipStore::new(catalog.connect(&target).expect("members"));
        let registration = PostgresRegistrationStore::new(catalog.connect(&target).unwrap());
        let ordinary_owner_person = register_same_person_account(&registration, &members, &signing_key, &owner, &identity, &device);
        assert!(client.query_one("SELECT account_managed FROM yichen_server.members WHERE member_id=$1 AND person_id=$2",
            &[&ordinary_owner_person, &owner.person_id]).unwrap().get::<_, bool>(0));
        assert_eq!(members.read_owner_principal(&owner).unwrap().unwrap().member_id, workspace);
        let member_count = members
            .member_profiles(&workspace)
            .expect("original members")
            .len();
        let roles = vec![
            "administrator".into(),
            "core_administrator".into(),
            "member".into(),
        ];
        pages
            .set_content_access(&workspace, "server.beichen_chat", true, &roles, 1, 100)
            .expect("enable");
        let service = conversation
            .synchronize_framework_actor(&workspace, "Current", None, 101)
            .expect("service");
        assert!(service.enabled);
        let profiles = members.member_profiles(&workspace).expect("profiles");
        assert_eq!(profiles.len(), member_count);
        assert!(!profiles.contains_key(&service.actor_id));
        assert_eq!(
            client
                .query_one(
                    "SELECT count(*) FROM yichen_server.members WHERE workspace_id = $1",
                    &[&workspace]
                )
                .expect("management count")
                .get::<_, i64>(0),
            member_count as i64
        );
        assert!(
            conversation
                .framework_ingress_batch(&workspace)
                .expect("no backfill")
                .is_empty()
        );
        let pending = seed_message(&mut client, &workspace, &public, &human, 200);
        assert!(pending > before_enable);
        pages
            .set_content_access(&workspace, "server.beichen_chat", true, &roles, 2, 300)
            .expect("role update");
        let batch = conversation
            .framework_ingress_batch(&workspace)
            .expect("pending retained");
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].message.workspace_event_sequence, pending);
        assert!(!batch[0].local_owner);
        let owner_member: String = client
            .query_one(
                "SELECT m.member_id FROM yichen_server.members m
                JOIN yichen_server.owners o ON o.workspace_id=m.workspace_id
                  AND o.person_id=m.person_id WHERE m.workspace_id=$1 AND m.status='active' AND NOT m.account_managed",
                &[&workspace],
            )
            .expect("stored owner member")
            .get(0);
        let owner_sequence = seed_message(&mut client, &workspace, &public, &owner_member, 301);
        let batch = conversation
            .framework_ingress_batch(&workspace)
            .expect("owner and ordinary member ingress");
        assert_eq!(batch.len(), 2);
        assert!(!batch[0].local_owner);
        assert!(
            batch[1].local_owner,
            "local-owner recognition uses the verified stored person, never the displayed name or role snapshot"
        );
        assert_eq!(batch[1].message.author_member_id, owner_member);
        let account_session = account_session(&PostgresServerAccountStore::new(catalog.connect(&target).unwrap()),
            &PostgresSessionStore::new(catalog.connect(&target).unwrap()), &signing_key, &owner, &device);
        assert_eq!(account_session.member_id, ordinary_owner_person);
        let mutation_id = "a5".repeat(16);
        let (account_sent, _) = conversation.send_idempotent(&ServerConversationMessageSendRequest {
            session: account_session, mutation_id: mutation_id.clone(), target: ServerConversationMessageTarget::PublicRoom,
            reply_to_message_id: None, body_text: "Same native person, ordinary Server account".into(), created_at_unix_ms: 302,
        }, &IdempotencyContext::new(mutation_id, "a6".repeat(32), WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION).unwrap(),
            9000).expect("ordinary account sends through the real conversation store");
        assert!(account_sent.message.workspace_event_sequence > owner_sequence);
        let batch = conversation.framework_ingress_batch(&workspace).unwrap();
        assert_eq!(batch.len(), 3);
        assert!(batch[1].local_owner, "the canonical owner remains native-owner ingress");
        assert!(!batch[2].local_owner, "same person and device never upgrade an account-managed member to local creator");
        assert_eq!(batch[2].message, account_sent.message);
        assert_eq!(batch[2].message.author_member_id, ordinary_owner_person);
        assert_eq!(batch[2].author_kind, yichen_contracts::ServerConversationIngressAuthorKind::User);
        conversation
            .acknowledge_framework_ingress(&workspace, account_sent.message.workspace_event_sequence)
            .expect("accepted");
        drop(conversation);
        let conversation =
            PostgresConversationStore::new(catalog.connect(&target).expect("restart"));
        assert!(
            conversation
                .framework_ingress_batch(&workspace)
                .expect("durable cursor")
                .is_empty()
        );
        let direct = "6".repeat(32);
        let mut pair = [human.clone(), service.actor_id.clone()];
        pair.sort();
        client.execute("INSERT INTO yichen_server.conversation_threads (thread_id,workspace_id,thread_kind,
            direct_member_low_id,direct_member_high_id,created_at_unix_ms,updated_at_unix_ms)
            VALUES ($1,$2,'direct',$3,$4,301,301)", &[&direct,&workspace,&pair[0],&pair[1]]).expect("direct");
        let direct_sequence = seed_message(&mut client, &workspace, &direct, &human, 310);
        client.execute("INSERT INTO yichen_server.conversation_threads (thread_id,workspace_id,thread_kind,
            direct_member_low_id,direct_member_high_id,created_at_unix_ms,updated_at_unix_ms)
            VALUES ($1,$2,'direct',$3,$4,301,301) ON CONFLICT DO NOTHING", &[&unrelated,&workspace,&human,&other]).expect("unrelated");
        seed_message(&mut client, &workspace, &unrelated, &other, 320);
        let batch = conversation
            .framework_ingress_batch(&workspace)
            .expect("only own direct");
        assert_eq!(batch.len(), 1);
        assert!(!batch[0].group);
        assert_eq!(batch[0].message.thread_id, direct);
        conversation
            .acknowledge_framework_ingress(&workspace, direct_sequence)
            .expect("accepted direct");
        pages
            .set_content_access(&workspace, "server.beichen_chat", false, &roles, 3, 400)
            .expect("disable");
        assert!(
            !conversation
                .synchronize_framework_actor(&workspace, "Renamed", None, 401)
                .expect("disabled")
                .enabled
        );
        let receipt = conversation
            .publish_framework_reply(&workspace, &direct, "intent:known", "reply", 410)
            .expect("finish accepted");
        assert_eq!(
            conversation
                .publish_framework_reply(&workspace, &direct, "intent:known", "reply", 411)
                .expect("idempotent"),
            receipt
        );
        assert_eq!(
            conversation
                .publish_framework_reply(&workspace, &unrelated, "intent:forged", "wrong", 420)
                .expect_err("unrelated thread denied")
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            client
                .query_one(
                    "SELECT count(*) FROM yichen_server.member_devices WHERE member_id = $1",
                    &[&service.actor_id]
                )
                .expect("no login")
                .get::<_, i64>(0),
            0
        );
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.conversation_read_cursors WHERE member_id = $1",
            &[&service.actor_id]).expect("no read specialization").get::<_,i64>(0),0);
        seed_message(&mut client, &workspace, &public, &human, 500);
        pages
            .set_content_access(&workspace, "server.beichen_chat", true, &roles, 4, 600)
            .expect("reopen");
        conversation
            .synchronize_framework_actor(&workspace, "Renamed", None, 601)
            .expect("resume member");
        assert!(
            conversation
                .framework_ingress_batch(&workspace)
                .expect("no disabled backlog or own reply")
                .is_empty()
        );
        let latest = seed_message(&mut client, &workspace, &public, &human, 610);
        assert_eq!(
            conversation
                .framework_ingress_batch(&workspace)
                .expect("new input")[0]
                .message
                .workspace_event_sequence,
            latest
        );
        let profile = conversation
            .framework_public_profile(&workspace, None)
            .expect("profile");
        assert_eq!(profile["display_name"], "Renamed");
        assert_eq!(
            conversation
                .framework_public_profile(&workspace, profile["revision"].as_u64())
                .expect("unchanged")["not_modified"],
            true
        );
        let session_id = "8".repeat(32);
        client
            .execute(
                "INSERT INTO yichen_server.short_sessions (session_id, workspace_id, server_id,
            member_id, person_id, device_id, policy_generation, state, created_at_unix_ms,
            last_seen_at_unix_ms, idle_expires_at_unix_ms, expires_at_unix_ms)
            VALUES ($1,$2,$3,$4,$5,$6,5,'active',620,620,10000,10000)",
                &[
                    &session_id,
                    &workspace,
                    &"b".repeat(32),
                    &human,
                    &"3".repeat(64),
                    &"9".repeat(32),
                ],
            )
            .expect("authenticated human session");
        let session = ServerConversationSessionRequest {
            workspace_id: workspace.clone(),
            session_id,
            member_id: human.clone(),
            session_policy_generation: 5,
        };
        let directory = conversation
            .directory(&ServerConversationDirectoryRequest {
                session: session.clone(),
                after_member_id: None,
                limit: 50,
                now_unix_ms: 630,
            })
            .expect("conversation contacts include actor");
        assert_eq!(directory.members.len(), member_count + 1);
        assert!(
            directory
                .members
                .iter()
                .any(|contact| contact.member_id == service.actor_id
                    && contact.display_name == "Renamed"
                    && contact.role_id == "framework")
        );
        for (index, target) in [other.clone(), service.actor_id.clone()]
            .into_iter()
            .enumerate()
        {
            let mutation_id = format!("{:032x}", 100 + index);
            let request = ServerConversationMessageSendRequest {
                session: session.clone(),
                mutation_id: mutation_id.clone(),
                target: ServerConversationMessageTarget::DirectMember {
                    member_id: target.clone(),
                },
                reply_to_message_id: None,
                body_text: "ordinary send".into(),
                created_at_unix_ms: 640,
            };
            let idempotency = IdempotencyContext::new(
                mutation_id,
                "a".repeat(64),
                WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            )
            .expect("idempotency");
            let (sent, _) = conversation
                .send_idempotent(&request, &idempotency, 9000)
                .expect("ordinary human/Framework direct send");
            assert_eq!(sent.thread.peer_member_id.as_deref(), Some(target.as_str()));
            assert_eq!(
                sent.thread.last_read_thread_sequence, 0,
                "sending must not acknowledge unseen messages in this thread"
            );
            assert_eq!(sent.thread.unread_count, sent.message.thread_sequence);
            let (replayed, _) = conversation
                .send_idempotent(&request, &idempotency, 9000)
                .expect("send replay does not mark history read");
            assert_eq!(replayed, sent);
            assert_eq!(
                client
                    .query_one(
                        "SELECT count(*) FROM yichen_server.conversation_read_cursors
                         WHERE workspace_id=$1 AND thread_id=$2 AND member_id=$3",
                        &[&workspace, &sent.thread.thread_id, &human],
                    )
                    .expect("read cursor is not invented by send")
                    .get::<_, i64>(0),
                0
            );
            let mut forged = request;
            forged.session.member_id = service.actor_id.clone();
            assert!(
                conversation
                    .send_idempotent(&forged, &idempotency, 9000)
                    .is_err(),
                "client cannot act as Framework identity"
            );
        }
        let threads = conversation
            .list_threads(&ServerConversationThreadListRequest {
                session,
                snapshot_workspace_event_sequence: None,
                before_workspace_event_sequence: None,
                before_thread_id: None,
                limit: 50,
                now_unix_ms: 650,
            })
            .expect("ordinary thread directory");
        assert!(
            threads
                .threads
                .iter()
                .any(
                    |thread| thread.peer_member_id.as_deref() == Some(service.actor_id.as_str())
                        && thread.display_name == "Renamed"
                )
        );
        assert!(
            conversation
                .publish_framework_reply(&workspace, &public, "response:public", "group reply", 660)
                .is_ok()
        );
        assert_eq!(
            members
                .member_profiles(&workspace)
                .expect("management remains human only")
                .len(),
            member_count
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated database");
    fs::remove_dir_all(&root).expect("cleanup owned temporary root");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
