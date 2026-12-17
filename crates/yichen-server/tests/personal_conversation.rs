use postgres::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{Arc, Barrier},
};
use yichen_contracts::{
    IdempotencyContext, ServerConversationGroupCreateRequest,
    ServerConversationGroupDissolveRequest, ServerConversationGroupsListRequest,
    ServerConversationMessageSendRequest, ServerConversationMessageTarget,
    ServerConversationMessagesRequest, ServerConversationSessionRequest,
    WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationDefinition, MigrationSet,
    PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::*;

#[path = "fixtures/personal_group_scenario.rs"]
mod groups;

#[path = "fixtures/pdi_typed_public_output.rs"]
mod typed_public_output;

#[path = "fixtures/pdi_v3_scenario.rs"]
mod pdi_v3;

#[path = "fixtures/conversation_media_scenario.rs"]
mod conversation_media;

// Synthetic native-only fixture. Production adapters must hold the real native
// identity/trust admission guards; no product route accepts this test authority.
struct NativeFixture;
impl PersonalConversationAdmission for NativeFixture {
    type Guard<'a> = ();
    fn enter<'a>(
        &'a self,
        _: &PersonalConversationPrincipal,
    ) -> Result<(), ServerConversationError> {
        Ok(())
    }
}

fn native(device: char, source: &str, account: char) -> PersonalConversationPrincipal {
    PersonalConversationPrincipal::from_native_authority(
        PersonalConversationHostBinding::from_native_profile(
            "a".repeat(64),
            "b".repeat(32),
            "local".into(),
            "synthetic_database".into(),
        )
        .unwrap(),
        "a".repeat(64),
        device.to_string().repeat(32),
        source.into(),
        account.to_string().repeat(64),
        "f".repeat(32),
        1,
    )
    .unwrap()
}

fn prepare_server(client: Client, workspace: &str) -> Client {
    let store = PostgresServerStore::new(client);
    store
        .prepare(
            &ServerWorkspaceRecord {
                workspace_id: workspace.into(),
                server_id: "2".repeat(32),
                display_name: "Synthetic".into(),
                server_public_key: "3".repeat(64),
                tls_certificate_sha256: "4".repeat(64),
                license_expires_at_unix_ms: None,
                state: ServerWorkspaceState::Provisioning,
                created_at_unix_ms: 1,
                activated_at_unix_ms: None,
            },
            &ServerOwnerRecord {
                workspace_id: workspace.into(),
                person_id: "5".repeat(64),
                identity_public_key: "6".repeat(64),
                device_id: "7".repeat(32),
                device_public_key: "8".repeat(64),
                bound_at_unix_ms: 1,
            },
        )
        .unwrap();
    store.activate(workspace, 2).unwrap();
    store.into_client().unwrap()
}

fn constraint_snapshot(client: &mut Client) -> Vec<(String, String)> {
    client.query("SELECT c.conrelid::regclass::text,c.conname||':'||pg_get_constraintdef(c.oid)
        FROM pg_constraint c JOIN pg_namespace n ON n.oid=c.connamespace WHERE n.nspname='yichen_server'
        AND c.conrelid::regclass::text NOT LIKE 'yichen_server.conversation_%'
        AND c.conrelid::regclass::text NOT LIKE 'yichen_server.framework_%' ORDER BY 1,2",&[]).unwrap()
        .into_iter().map(|row|(row.get(0),row.get(1))).collect()
}

fn publish(
    principal: &PersonalConversationPrincipal,
    conversation: &str,
    mutation: &str,
    body: &str,
) -> PersonalConversationPublish {
    PersonalConversationPublish {
        conversation_id: conversation.into(),
        mutation_id: mutation.into(),
        body: body.into(),
        reply_to_message_id: None,
        author: PersonalConversationAuthor {
            actor_id: principal.native_principal_id().into(),
            actor_kind: PersonalConversationActorKind::Human,
            display_name: "Synthetic Human".into(),
            source_device_id: principal.device_id().into(),
            source_workspace_id: principal.source_workspace_id().into(),
            avatar_data_url: None,
        },
    }
}
fn profile(revision: &str, name: &str) -> PersonalConversationProfilePublish {
    PersonalConversationProfilePublish {
        revision: revision.into(),
        display_name: name.into(),
        avatar_data_url: None,
    }
}
fn digest(value: &Value) -> String {
    format!("{:x}", Sha256::digest(serde_json::to_vec(value).unwrap()))
}
// Only the explicitly approved historical read-only fixture uses this old checksum.
fn historical_versionless_ai_request(
    publication: &str,
    event: &PersonalConversationEvent,
) -> PersonalConversationAiPublish {
    let session = format!(
        "framework:local:{}:{}",
        event.conversation.kind, event.conversation.id
    );
    let output = json!({
        "action_id":format!("sout_{}",&digest(&json!(["pdi.external.action.v1",publication]))[..32]),
        "case_id":format!("run_{}",&digest(&json!(["pdi.external.case.v1",publication]))[..32]),
        "connector_id":"yichen.framework.main", "output_type":"send_message", "memory_policy":"write",
        "payload_refs":[],"send_policy":{},"tags":[],"metadata":{"response_kind":"final","sequence":1},
        "target":{"kind":if event.conversation.kind=="direct" {"direct_session"} else {"group_session"},
            "target_id":session,"thread_id":null,"metadata":{},"address":{"workspace_id":"local","transport":"personal",
                "conversation_id":event.conversation.id,"account_id":event.actor.account_id,"session_id":session,"scope":event.conversation.kind}},
        "payload_parts":[{"part_id":format!("part_{}",&digest(&json!(["pdi.external.part.v1",publication,0]))[..32]),
            "part_type":"text","content":"Synthetic AI response","asset_ref":null,"attachment":null,"mime_type":null,
            "duration_seconds":null,"size_bytes":null,"alt_text":null,"transcript":null,"metadata":{}}]});
    PersonalConversationAiPublish {
        publication_id: publication.into(),
        event_id: event.event_id.clone(),
        conversation_id: event.conversation.id.clone(),
        output_sha256: digest(&output),
        output,
    }
}

fn ai_request(
    publication: &str,
    event: &PersonalConversationEvent,
) -> PersonalConversationAiPublish {
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/pdi_python_public_output_v1.json"
    )).expect("original Python typed public-output golden");
    let mut output = fixture["publication"]["output"].clone();
    output["action_id"] = json!(format!("sout_{}", &digest(&json!(["pdi.external.action.v1", publication]))[..32]));
    output["case_id"] = json!(format!("run_{}", &digest(&json!(["pdi.external.case.v1", publication]))[..32]));
    output["payload_parts"][0]["part_id"] = json!(format!("part_{}", &digest(&json!(["pdi.external.part.v1", publication, 0]))[..32]));
    let session = format!("framework:local:{}:{}", event.conversation.kind, event.conversation.id);
    let target = output["target"].as_object_mut().unwrap();
    target.insert("kind".into(), json!(if event.conversation.kind == "direct" { "direct_session" } else { "group_session" }));
    target.insert("target_id".into(), json!(session));
    let address = target.get_mut("address").unwrap().as_object_mut().unwrap();
    for (key, value) in [
        ("workspace_id", "local"), ("transport", "personal"),
        ("conversation_id", event.conversation.id.as_str()),
        ("account_id", event.actor.account_id.as_str()),
        ("actor_id", event.actor.account_id.as_str()),
        ("actor_display_name", event.actor.display_name.as_str()),
        ("session_id", session.as_str()), ("scope", event.conversation.kind.as_str()),
    ] {
        address.insert(key.into(), json!(value));
    }
    PersonalConversationAiPublish { publication_id: publication.into(), event_id: event.event_id.clone(),
        conversation_id: event.conversation.id.clone(), output_sha256: digest(&output), output }
}

#[test]
#[ignore = "requires a fresh owned PostgreSQL 17 fixture, never an existing Data"]
fn original_owner_scope_upgrade_personal_receipts_and_exact_relay() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root =
        PathBuf::from(std::env::var_os("YICHEN_PDI_PG_ROOT").expect("explicit new fixture root"));
    let key = WorkspaceDatabaseKey::new("a".repeat(32)).unwrap();
    let fresh_key = WorkspaceDatabaseKey::new("b".repeat(32)).unwrap();
    let server_session = ServerConversationSessionRequest {
        workspace_id: "1".repeat(32),
        session_id: "8".repeat(32),
        member_id: "1".repeat(32),
        session_policy_generation: 1,
    };
    server_session
        .validate()
        .expect("preflight native fixture Server session DTO");
    ServerConversationMessagesRequest {
        session: server_session.clone(),
        thread_id: "9".repeat(32),
        before_thread_sequence: None,
        limit: 10,
        now_unix_ms: 10,
    }
    .validate()
    .expect("preflight legacy read DTO");
    assert!(!root.exists(), "fixture must be new");
    std::fs::create_dir_all(&root).unwrap();
    let cluster = root.join("Data");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).unwrap();
    let mut initdb_exit = None;
    eprintln!("pdi-c stage=initdb_begin");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize_with_initdb_observation(&credential, &mut initdb_exit)
        .unwrap();
    eprintln!("pdi-c stage=initdb_collected receipt={initdb_exit:?}");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    eprintln!(
        "pdi-c stage=manager_started outcome={:?}",
        manager.start().unwrap()
    );
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let migrations = server_migration_set().unwrap();
        let latest = migrations.migrations().last().unwrap().version();
        assert!(latest >= 36, "exercise scope, relay, media, files, cache and sessions");
        let previous = MigrationSet::new(
            migrations.module().clone(),
            migrations.migrations()[..29].to_vec(),
        )
        .unwrap();
        catalog.apply_migrations(&target, &previous).unwrap();
        let workspace = "1".repeat(32);
        let mut client = prepare_server(catalog.connect(&target).unwrap(), &workspace);
        let public = "9".repeat(32);
        let ai = "d".repeat(32);
        let group = "e".repeat(32);
        client.execute("INSERT INTO yichen_server.conversation_actors(workspace_id,actor_id) VALUES ($1,$2)",&[&workspace,&ai]).unwrap();
        client.execute("INSERT INTO yichen_server.framework_connector(workspace_id,actor_id,display_name) VALUES ($1,$2,'Existing AI')",
            &[&workspace,&ai]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_workspace_sequences(workspace_id,last_event_sequence) VALUES ($1,1)",&[&workspace]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,latest_thread_sequence,
            latest_workspace_event_sequence,created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,'public_room',1,1,3,3)",&[&public,&workspace]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_messages(message_id,workspace_id,thread_id,author_member_id,author_display_name,
            author_role_id,author_role_label,author_role_kind,body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms)
            VALUES ($1,$2,$3,$2,'Original Name','core_administrator','Original Role','core_administrator','Original History',1,1,3)",
            &[&"f".repeat(32),&workspace,&public]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,created_at_unix_ms,updated_at_unix_ms)
            VALUES ($1,$2,'group',3,3)",&[&group,&workspace]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_groups(workspace_id,thread_id,display_name,creator_member_id,created_at_unix_ms)
            VALUES ($1,$2,'Original Group',$1,3)",&[&workspace,&group]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_group_members(workspace_id,thread_id,actor_id) VALUES ($1,$2,$1),($1,$2,$3)",
            &[&workspace,&group,&ai]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_read_cursors(workspace_id,thread_id,member_id,last_read_thread_sequence,updated_at_unix_ms)
            VALUES ($1,$2,$1,1,3)",&[&workspace,&public]).unwrap();
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,
            created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES ($1,$2,$3,$2,$4,$5,1,'active',3,3,100000,100000)",
            &[&server_session.session_id,&workspace,&"2".repeat(32),&"5".repeat(64),&"7".repeat(32)]).unwrap();
        let unchanged_constraints = constraint_snapshot(&mut client);
        let unchanged_roles:String=client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY role_id)::text FROM yichen_server.server_roles r",&[]).unwrap().get(0);
        let unchanged_rooms:String=client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY actor_id)::text FROM yichen_server.pixel_room_system_presence r",&[]).unwrap().get(0);
        let mut failed = migrations.migrations()[..29].to_vec();
        failed.push(
            MigrationDefinition::new(
                30,
                format!(
                    "{}\n SELECT * FROM pdi_intentionally_missing_relation;",
                    include_str!("../src/conversation_scope_migration.sql")
                ),
            )
            .unwrap(),
        );
        assert!(
            catalog
                .apply_migrations(
                    &target,
                    &MigrationSet::new(migrations.module().clone(), failed).unwrap()
                )
                .is_err()
        );
        assert!(
            client
                .query_one(
                    "SELECT to_regclass('yichen_server.conversation_scopes') IS NULL",
                    &[]
                )
                .unwrap()
                .get::<_, bool>(0)
        );
        assert_eq!(client.query_one("SELECT max(version) FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server'",&[]).unwrap().get::<_,i32>(0),29);
        assert_eq!(
            catalog
                .apply_migrations(&target, &migrations)
                .unwrap()
                .applied_versions,
            (30..=latest).collect::<Vec<_>>()
        );
        assert!(
            catalog
                .apply_migrations(&target, &migrations)
                .unwrap()
                .applied_versions
                .is_empty()
        );
        eprintln!("pdi-c stage=migration29_failure_rollback30_upgrade_repeat_passed");
        // V35 adds a receiver-only cache outside the conversation_* namespace.
        let upgraded_constraints = constraint_snapshot(&mut client);
        let (cache, legacy): (Vec<_>, Vec<_>) = upgraded_constraints
            .iter()
            .partition(|(table, _)| table == "yichen_server.remote_human_display_cache");
        assert_eq!(legacy, unchanged_constraints.iter().collect::<Vec<_>>());
        assert_eq!(cache.len(), 10, "display cache primary key and nine checks");
        assert_eq!(unchanged_roles,client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY role_id)::text FROM yichen_server.server_roles r",&[]).unwrap().get::<_,String>(0));
        assert_eq!(unchanged_rooms,client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY actor_id)::text FROM yichen_server.pixel_room_system_presence r",&[]).unwrap().get::<_,String>(0));
        assert_eq!(client.query_one("SELECT scope_kind FROM yichen_server.conversation_scopes WHERE workspace_id=$1",&[&workspace]).unwrap().get::<_,String>(0),"server");
        assert_eq!(client.query_one("SELECT actor_kind FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$2",&[&workspace,&ai]).unwrap().get::<_,String>(0),"ai");
        assert!(client.query_one("SELECT author_avatar_data_url IS NULL FROM yichen_server.conversation_messages WHERE message_id=$1",&[&"f".repeat(32)]).unwrap().get::<_,bool>(0));
        let store = Arc::new(PostgresConversationStore::with_additional_clients(
            catalog.connect(&target).unwrap(),
            [catalog.connect(&target).unwrap()],
        ));
        let session = server_session;
        let old = store
            .messages(&ServerConversationMessagesRequest {
                session: session.clone(),
                thread_id: public.clone(),
                before_thread_sequence: None,
                limit: 10,
                now_unix_ms: 10,
            })
            .unwrap();
        assert_eq!(old.messages[0].body_text, "Original History");
        assert_eq!(old.messages[0].author_role_label, "Original Role");
        let human = native('c', "phone-local", 'd');
        let host = native('b', "local", 'e');
        let scope = store
            .personal_initialize(&human, &NativeFixture, 10)
            .unwrap();
        assert_eq!(
            scope,
            store
                .personal_initialize(&human, &NativeFixture, 11)
                .unwrap()
        );
        assert_ne!(scope.scope_id, workspace);
        assert_ne!(scope.human_actor_id, human.native_principal_id());
        assert_eq!(
            client
                .query_one("SELECT count(*) FROM yichen_server.members", &[])
                .unwrap()
                .get::<_, i64>(0),
            1
        );
        assert!(
            store
                .personal_history(&human, &NativeFixture, &public, None, 10, 12)
                .is_err()
        );
        assert!(
            store
                .messages(&ServerConversationMessagesRequest {
                    session,
                    thread_id: scope.public_conversation_id.clone(),
                    before_thread_sequence: None,
                    limit: 10,
                    now_unix_ms: 12
                })
                .is_err()
        );
        let phone_profile = store
            .personal_profile_publish(&human, &NativeFixture, &profile("r1", "Phone AI"), 12)
            .unwrap();
        store
            .personal_profile_publish(&host, &NativeFixture, &profile("r1", "Host AI"), 12)
            .unwrap();
        assert!(
            store
                .personal_pull(&human, &NativeFixture, None, 40, 13)
                .unwrap()
                .events
                .is_empty()
        );
        assert!(
            store
                .personal_profile_publish(&human, &NativeFixture, &profile("r1", "Conflicting"), 13)
                .is_err()
        );
        store
            .personal_set_accepting(&human, &NativeFixture, true, 14)
            .unwrap();
        store
            .personal_set_accepting(&host, &NativeFixture, true, 14)
            .unwrap();
        let directory = store
            .personal_directory(&human, &NativeFixture, None, 40, 15)
            .unwrap();
        assert_eq!(directory.contacts.len(), 2);
        assert_eq!(
            directory.public_conversation_id,
            scope.public_conversation_id
        );
        let direct = directory
            .contacts
            .iter()
            .find(|contact| contact.actor_id == phone_profile.actor_id)
            .unwrap()
            .conversation_id
            .clone();
        for (id, body) in [("a", "A"), ("b", "B"), ("c", "C")] {
            store
                .personal_publish(
                    &human,
                    &NativeFixture,
                    &publish(&human, &scope.public_conversation_id, id, body),
                    20,
                )
                .unwrap();
        }
        client.batch_execute("CREATE FUNCTION yichen_server.pdi_test_receipt_failure() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN IF NEW.mutation_id='rollback-fixture' THEN RAISE EXCEPTION 'synthetic receipt failure'; END IF; RETURN NEW; END; $$;
            CREATE TRIGGER pdi_test_receipt_failure BEFORE INSERT ON yichen_server.conversation_mutation_receipts
            FOR EACH ROW EXECUTE FUNCTION yichen_server.pdi_test_receipt_failure()").unwrap();
        let rollback = publish(
            &human,
            &scope.public_conversation_id,
            "rollback-fixture",
            "Must not become an orphan message",
        );
        assert!(
            store
                .personal_publish(&human, &NativeFixture, &rollback, 20)
                .is_err()
        );
        assert!(matches!(
            store
                .personal_receipt(&human, &NativeFixture, &rollback.mutation_id, 20)
                .unwrap(),
            PersonalConversationReceipt::NotFound { .. }
        ));
        assert_eq!(client.query_one("SELECT last_event_sequence FROM yichen_server.conversation_workspace_sequences WHERE workspace_id=$1",&[&scope.scope_id]).unwrap().get::<_,i64>(0),3);
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id=$1",&[&scope.scope_id]).unwrap().get::<_,i64>(0),3);
        client.batch_execute("DROP TRIGGER pdi_test_receipt_failure ON yichen_server.conversation_mutation_receipts;
            DROP FUNCTION yichen_server.pdi_test_receipt_failure()").unwrap();
        let events = store
            .personal_pull(&human, &NativeFixture, None, 40, 21)
            .unwrap()
            .events;
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].actor.kind, "user");
        assert_eq!(events[0].actor.account_id, human.native_principal_id());
        let accepted = vec![
            events[0].event_id.clone(),
            events[2].event_id.clone(),
            "never-issued".into(),
        ];
        assert_eq!(
            store
                .personal_ack(&human, &NativeFixture, &accepted, 22)
                .unwrap()
                .acknowledged_event_ids
                .len(),
            2
        );
        let sparse = store
            .personal_pull(&human, &NativeFixture, Some("999999"), 40, 23)
            .unwrap();
        assert_eq!(sparse.events.len(), 1);
        assert_eq!(sparse.events[0].event_id, events[1].event_id);
        assert!(
            store
                .personal_ack(&host, &NativeFixture, &[events[0].event_id.clone()], 23)
                .unwrap()
                .acknowledged_event_ids
                .is_empty()
        );
        let request = publish(
            &human,
            &direct,
            "same-business-id-unaltered-on-retry",
            "private to phone",
        );
        let barrier = Barrier::new(2);
        let (first, second) = std::thread::scope(|scope| {
            let left = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_publish(&human, &NativeFixture, &request, 24)
                    .unwrap()
            });
            let right = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_publish(&human, &NativeFixture, &request, 24)
                    .unwrap()
            });
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_eq!(first, second);
        assert_eq!(
            first,
            store
                .personal_receipt(&human, &NativeFixture, &request.mutation_id, 25)
                .unwrap()
        );
        let other_source = native('c', "another-native-workspace", 'd');
        assert!(matches!(
            store
                .personal_receipt(&other_source, &NativeFixture, &request.mutation_id, 25)
                .unwrap(),
            PersonalConversationReceipt::NotFound { .. }
        ));
        let mut conflicting = request.clone();
        conflicting.body = "different".into();
        assert_eq!(
            store
                .personal_publish(&human, &NativeFixture, &conflicting, 25)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::IdempotencyConflict
        );
        let host_events = store
            .personal_pull(&host, &NativeFixture, None, 40, 26)
            .unwrap();
        assert!(
            host_events
                .events
                .iter()
                .all(|event| event.conversation.id != direct)
        );
        let unaccepted = ai_request("unaccepted", &events[1]);
        assert!(
            store
                .personal_ai_publish(&human, &NativeFixture, &unaccepted, 26)
                .is_err()
        );
        store
            .personal_stop_accepting(&human, &NativeFixture, 27)
            .unwrap();
        let outbound = ai_request("pdi-ai-exact-publication", &events[0]);
        let barrier = Barrier::new(2);
        let (receipt, concurrent) = std::thread::scope(|scope| {
            let left = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_ai_publish(&human, &NativeFixture, &outbound, 28)
                    .unwrap()
            });
            let right = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_ai_publish(&human, &NativeFixture, &outbound, 28)
                    .unwrap()
            });
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_eq!(receipt, concurrent);
        assert_eq!(
            receipt,
            store
                .personal_ai_publish(&human, &NativeFixture, &outbound, 29)
                .unwrap()
        );
        assert_eq!(
            receipt,
            store
                .personal_ai_receipt(&human, &NativeFixture, &outbound.publication_id, 30)
                .unwrap()
        );
        let mut tampered = outbound.clone();
        tampered.conversation_id = direct;
        assert!(
            store
                .personal_ai_publish(&human, &NativeFixture, &tampered, 30)
                .is_err()
        );
        let mut private = outbound.clone();
        private.publication_id = "private-leak".into();
        private.output["metadata"]["response_id"] = json!("private-response");
        private.output_sha256 = digest(&private.output);
        assert!(
            store
                .personal_ai_publish(&human, &NativeFixture, &private, 30)
                .is_err()
        );
        let mut raster = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(8, 8)
            .write_to(&mut raster, image::ImageFormat::Png)
            .unwrap();
        let avatar = format!(
            "data:image/png;base64,{}",
            <base64ct::Base64 as base64ct::Encoding>::encode_string(raster.get_ref())
        );
        let mut renamed = profile("r2", "Renamed AI");
        renamed.avatar_data_url = Some(avatar.clone());
        store
            .personal_profile_publish(&human, &NativeFixture, &renamed, 31)
            .unwrap();
        let with_avatar = store
            .personal_profile(
                &human,
                &NativeFixture,
                &phone_profile.actor_id,
                human.device_id(),
                human.source_workspace_id(),
                None,
                32,
            )
            .unwrap();
        assert_eq!(with_avatar.avatar_data_url, Some(avatar));
        let before_clear = store
            .personal_directory(&human, &NativeFixture, None, 40, 32)
            .unwrap()
            .directory_revision;
        store
            .personal_profile_publish(&human, &NativeFixture, &profile("r3", "Renamed AI"), 32)
            .unwrap();
        assert_ne!(
            before_clear,
            store
                .personal_directory(&human, &NativeFixture, None, 40, 32)
                .unwrap()
                .directory_revision
        );
        assert!(
            store
                .personal_profile(
                    &human,
                    &NativeFixture,
                    &phone_profile.actor_id,
                    human.device_id(),
                    human.source_workspace_id(),
                    None,
                    32
                )
                .unwrap()
                .avatar_data_url
                .is_none()
        );
        assert!(
            !store
                .personal_profile(
                    &human,
                    &NativeFixture,
                    &phone_profile.actor_id,
                    human.device_id(),
                    human.source_workspace_id(),
                    None,
                    32
                )
                .unwrap()
                .display_name
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .personal_profile_publish(
                    &human,
                    &NativeFixture,
                    &profile("r1", "Old Revision Conflicting"),
                    32
                )
                .is_err()
        );
        assert!(
            store
                .personal_pull(&human, &NativeFixture, None, 40, 32)
                .unwrap()
                .events
                .is_empty()
        );
        let history = store
            .personal_history(
                &human,
                &NativeFixture,
                &scope.public_conversation_id,
                None,
                40,
                33,
            )
            .unwrap();
        assert_eq!(history.messages.len(), 4);
        assert_eq!(history.messages[3].author.display_name, "Phone AI");
        assert!(
            history
                .messages
                .iter()
                .all(|message| message.author.avatar_data_url.is_none())
        );
        assert!(client.query_one("SELECT count(*)=0 FROM yichen_server.conversation_messages WHERE workspace_id=$1
            AND (author_role_id IS NOT NULL OR author_role_label IS NOT NULL OR author_role_kind IS NOT NULL)",&[&scope.scope_id]).unwrap().get::<_,bool>(0));
        // Fresh Personal and then original Server initialization in one database.
        catalog.ensure_workspace_database(&fresh_key).unwrap();
        let fresh = DatabaseTarget::workspace(&fresh_key);
        catalog.apply_migrations(&fresh, &migrations).unwrap();
        let fresh_store = PostgresConversationStore::new(catalog.connect(&fresh).unwrap());
        let personal = fresh_store
            .personal_initialize(&human, &NativeFixture, 40)
            .unwrap();
        let mut fresh_client = catalog.connect(&fresh).unwrap();
        assert_eq!(upgraded_constraints, constraint_snapshot(&mut fresh_client));
        assert_eq!(
            fresh_client
                .query_one("SELECT count(*) FROM yichen_server.workspaces", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        let mut fresh_client = prepare_server(fresh_client, &workspace);
        assert_eq!(
            fresh_client
                .query_one(
                    "SELECT count(*) FROM yichen_server.conversation_scopes",
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            2
        );
        assert_eq!(fresh_client.query_one("SELECT actor_kind FROM yichen_server.conversation_actors WHERE workspace_id=$1 AND actor_id=$1",&[&workspace]).unwrap().get::<_,String>(0),"human");
        let server_thread = "6".repeat(32);
        fresh_client.execute("INSERT INTO yichen_server.conversation_threads
            (thread_id,workspace_id,thread_kind,created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,'public_room',40,40)",
            &[&server_thread,&workspace]).unwrap();
        fresh_client.execute("INSERT INTO yichen_server.conversation_messages
            (message_id,workspace_id,thread_id,author_member_id,author_display_name,author_role_id,author_role_label,author_role_kind,
             body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms)
            VALUES ($1,$2,$3,$2,'Server Owner','core_administrator','Core','core_administrator','Server deletion history',1,1,40)",
            &[&"7".repeat(32),&workspace,&server_thread]).unwrap();
        fresh_client
            .execute(
                "DELETE FROM yichen_server.workspaces WHERE workspace_id=$1",
                &[&workspace],
            )
            .unwrap();
        assert_eq!(
            fresh_client
                .query_one(
                    "SELECT workspace_id FROM yichen_server.conversation_scopes",
                    &[]
                )
                .unwrap()
                .get::<_, String>(0),
            personal.scope_id
        );
        eprintln!(
            "pdi-c stage=scope_actor_snapshots_sparse_ack_atomic_human_ai_receipts_server_lifecycle_passed"
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop only the owned fixture");
    eprintln!("pdi-c stage=manager_stopped");
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

// This continuation exists to retain the already observed v29/rollback/v30
// evidence without repeatedly initializing PostgreSQL or rewriting that DB.
#[test]
#[ignore = "explicitly approved stopped synthetic a02 only; creates one new workspace database"]
fn personal_owner_business_after_exact_sql_repair_in_approved_stopped_a02() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let root =
        PathBuf::from(std::env::var_os("YICHEN_PDI_PG_ROOT").expect("approved fixture root"))
            .canonicalize()
            .unwrap();
    assert_eq!(
        root,
        repo.join(".validation/pdi-20261017/pg-c-20261017-a02")
            .canonicalize()
            .unwrap()
    );
    let cluster = root.join("Data").canonicalize().unwrap();
    assert!(cluster.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(cluster.join("PG_VERSION"))
            .unwrap()
            .trim(),
        "17"
    );
    assert!(
        !cluster.join("postmaster.pid").exists(),
        "owned manager must have stopped before continuation"
    );
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("read-only PG17 runtime"))
            .canonicalize()
            .unwrap();
    let key = WorkspaceDatabaseKey::new("c".repeat(32)).unwrap();
    let session = ServerConversationSessionRequest {
        workspace_id: "1".repeat(32),
        session_id: "8".repeat(32),
        member_id: "1".repeat(32),
        session_policy_generation: 1,
    };
    session.validate().expect("preflight Server session");
    let server_read = ServerConversationMessagesRequest {
        session: session.clone(),
        thread_id: "9".repeat(32),
        before_thread_sequence: None,
        limit: 10,
        now_unix_ms: 60,
    };
    server_read.validate().expect("preflight Server request");
    let human = native('c', "phone-local", 'd');
    let host = native('b', "local", 'e');
    let credential = BootstrapCredential::from_secret("c".repeat(64)).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    eprintln!(
        "pdi-c continuation=approved_a02 metadata=PG17/stopped/exact_owned_path credential=original_synthetic"
    );
    eprintln!(
        "pdi-c stage=manager_started outcome={:?}",
        manager.start().unwrap()
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let target = DatabaseTarget::workspace(&key);
        let mut client = catalog.connect(&target).unwrap();
        assert_eq!(client.query_one("SELECT max(version) FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server'",&[]).unwrap().get::<_,i32>(0),30);
        assert!(
            client
                .query_one(
                    "SELECT (SELECT count(*) FROM yichen_server.workspaces)=0
            AND (SELECT count(*) FROM yichen_server.members)=0
            AND (SELECT count(*) FROM yichen_server.conversation_messages)=0
            AND (SELECT count(*) FROM yichen_server.conversation_native_profiles)=0",
                    &[]
                )
                .unwrap()
                .get::<_, bool>(0),
            "only the known pre-profile rollback boundary may resume; never reset data"
        );
        let store = Arc::new(PostgresConversationStore::with_additional_clients(
            catalog.connect(&target).unwrap(),
            [catalog.connect(&target).unwrap()],
        ));
        let scope = store
            .personal_initialize(&human, &NativeFixture, 10)
            .unwrap();
        assert_eq!(
            scope,
            store
                .personal_initialize(&human, &NativeFixture, 11)
                .unwrap()
        );
        assert_ne!(scope.human_actor_id, human.native_principal_id());
        assert_eq!(
            client
                .query_one("SELECT count(*) FROM yichen_server.workspaces", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        assert_eq!(
            client
                .query_one("SELECT count(*) FROM yichen_server.members", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        let phone = store
            .personal_profile_publish(&human, &NativeFixture, &profile("r1", "Phone AI"), 12)
            .unwrap();
        store
            .personal_profile_publish(&host, &NativeFixture, &profile("r1", "Host AI"), 12)
            .unwrap();
        assert!(
            store
                .personal_pull(&human, &NativeFixture, None, 40, 13)
                .unwrap()
                .events
                .is_empty()
        );
        assert!(
            store
                .personal_profile_publish(&human, &NativeFixture, &profile("r1", "Conflict"), 13)
                .is_err()
        );
        store
            .personal_set_accepting(&human, &NativeFixture, true, 14)
            .unwrap();
        store
            .personal_set_accepting(&host, &NativeFixture, true, 14)
            .unwrap();
        let directory = store
            .personal_directory(&human, &NativeFixture, None, 40, 15)
            .unwrap();
        assert_eq!(directory.contacts.len(), 2);
        assert_eq!(
            directory.public_conversation_id,
            scope.public_conversation_id
        );
        let direct = directory
            .contacts
            .iter()
            .find(|contact| contact.actor_id == phone.actor_id)
            .unwrap()
            .conversation_id
            .clone();
        for id in ["A", "B", "C"] {
            store
                .personal_publish(
                    &human,
                    &NativeFixture,
                    &publish(&human, &scope.public_conversation_id, id, id),
                    20,
                )
                .unwrap();
        }
        // Repeated true is idempotent and cannot move the lower bound past A/B/C.
        store
            .personal_set_accepting(&human, &NativeFixture, true, 21)
            .unwrap();
        client.batch_execute("CREATE FUNCTION yichen_server.pdi_test_receipt_failure() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN IF NEW.mutation_id='rollback-fixture' THEN RAISE EXCEPTION 'synthetic receipt failure'; END IF; RETURN NEW; END; $$;
            CREATE TRIGGER pdi_test_receipt_failure BEFORE INSERT ON yichen_server.conversation_mutation_receipts
            FOR EACH ROW EXECUTE FUNCTION yichen_server.pdi_test_receipt_failure()").unwrap();
        let failed = publish(
            &human,
            &scope.public_conversation_id,
            "rollback-fixture",
            "Must roll back",
        );
        assert!(
            store
                .personal_publish(&human, &NativeFixture, &failed, 21)
                .is_err()
        );
        assert!(matches!(
            store
                .personal_receipt(&human, &NativeFixture, &failed.mutation_id, 21)
                .unwrap(),
            PersonalConversationReceipt::NotFound { .. }
        ));
        assert_eq!(client.query_one("SELECT last_event_sequence FROM yichen_server.conversation_workspace_sequences WHERE workspace_id=$1",&[&scope.scope_id]).unwrap().get::<_,i64>(0),3);
        client.batch_execute("DROP TRIGGER pdi_test_receipt_failure ON yichen_server.conversation_mutation_receipts;
            DROP FUNCTION yichen_server.pdi_test_receipt_failure()").unwrap();
        let events = store
            .personal_pull(&human, &NativeFixture, None, 40, 22)
            .unwrap()
            .events;
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].actor.kind, "user");
        assert_eq!(events[0].actor.account_id, human.native_principal_id());
        let accepted = store
            .personal_ack(
                &human,
                &NativeFixture,
                &[
                    events[0].event_id.clone(),
                    events[2].event_id.clone(),
                    "never-issued".into(),
                ],
                23,
            )
            .unwrap();
        assert_eq!(accepted.acknowledged_event_ids.len(), 2);
        let remaining = store
            .personal_pull(&human, &NativeFixture, Some("999999"), 40, 24)
            .unwrap();
        assert_eq!(remaining.events.len(), 1);
        assert_eq!(remaining.events[0].event_id, events[1].event_id);
        assert!(
            store
                .personal_ack(&host, &NativeFixture, &[events[0].event_id.clone()], 24)
                .unwrap()
                .acknowledged_event_ids
                .is_empty()
        );
        let intent = publish(
            &human,
            &direct,
            "full-stable-mutation-id",
            "private only to phone AI",
        );
        let barrier = Barrier::new(2);
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_publish(&human, &NativeFixture, &intent, 25)
                    .unwrap()
            });
            let right = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_publish(&human, &NativeFixture, &intent, 25)
                    .unwrap()
            });
            (left.join().unwrap(), right.join().unwrap())
        });
        assert_eq!(left, right);
        assert_eq!(
            left,
            store
                .personal_receipt(&human, &NativeFixture, &intent.mutation_id, 26)
                .unwrap()
        );
        let mut conflict = intent.clone();
        conflict.body = "changed".into();
        assert_eq!(
            store
                .personal_publish(&human, &NativeFixture, &conflict, 26)
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::IdempotencyConflict
        );
        let other = native('c', "another-native-source", 'd');
        assert!(matches!(
            store
                .personal_receipt(&other, &NativeFixture, &intent.mutation_id, 26)
                .unwrap(),
            PersonalConversationReceipt::NotFound { .. }
        ));
        assert!(
            store
                .personal_pull(&host, &NativeFixture, None, 40, 26)
                .unwrap()
                .events
                .iter()
                .all(|event| event.conversation.id != direct)
        );
        assert!(
            store
                .personal_ai_publish(
                    &human,
                    &NativeFixture,
                    &ai_request("unaccepted-event", &events[1]),
                    27
                )
                .is_err()
        );
        store
            .personal_stop_accepting(&human, &NativeFixture, 27)
            .unwrap();
        let output = ai_request("pdi-ai-exact-publication", &events[0]);
        let barrier = Barrier::new(2);
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_ai_publish(&human, &NativeFixture, &output, 28)
                    .unwrap()
            });
            let second = scope.spawn(|| {
                barrier.wait();
                store
                    .personal_ai_publish(&human, &NativeFixture, &output, 28)
                    .unwrap()
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(first, second);
        assert_eq!(
            first,
            store
                .personal_ai_receipt(&human, &NativeFixture, &output.publication_id, 29)
                .unwrap()
        );
        let mut invalid = output.clone();
        invalid.conversation_id = direct;
        assert!(
            store
                .personal_ai_publish(&human, &NativeFixture, &invalid, 29)
                .is_err()
        );
        let mut private = ai_request("private-fields-must-not-leak", &events[0]);
        private.output["metadata"]["response_id"] = json!("private-local-response");
        private.output_sha256 = digest(&private.output);
        assert!(
            store
                .personal_ai_publish(&human, &NativeFixture, &private, 29)
                .is_err()
        );
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(8, 8)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let avatar = format!(
            "data:image/png;base64,{}",
            <base64ct::Base64 as base64ct::Encoding>::encode_string(bytes.get_ref())
        );
        let mut updated = profile("r2", "Renamed AI");
        updated.avatar_data_url = Some(avatar.clone());
        store
            .personal_profile_publish(&human, &NativeFixture, &updated, 30)
            .unwrap();
        assert_eq!(
            store
                .personal_profile(
                    &human,
                    &NativeFixture,
                    &phone.actor_id,
                    human.device_id(),
                    human.source_workspace_id(),
                    None,
                    30
                )
                .unwrap()
                .avatar_data_url,
            Some(avatar)
        );
        let revision = store
            .personal_directory(&human, &NativeFixture, None, 40, 30)
            .unwrap()
            .directory_revision;
        store
            .personal_profile_publish(&human, &NativeFixture, &profile("r3", "Renamed AI"), 31)
            .unwrap();
        assert_ne!(
            revision,
            store
                .personal_directory(&human, &NativeFixture, None, 40, 31)
                .unwrap()
                .directory_revision
        );
        assert!(
            store
                .personal_profile(
                    &human,
                    &NativeFixture,
                    &phone.actor_id,
                    human.device_id(),
                    human.source_workspace_id(),
                    None,
                    31
                )
                .unwrap()
                .avatar_data_url
                .is_none()
        );
        assert!(
            store
                .personal_profile_publish(
                    &human,
                    &NativeFixture,
                    &profile("r1", "Conflicting old revision"),
                    31
                )
                .is_err()
        );
        assert!(
            store
                .personal_pull(&human, &NativeFixture, None, 40, 31)
                .unwrap()
                .events
                .is_empty()
        );
        let history = store
            .personal_history(
                &human,
                &NativeFixture,
                &scope.public_conversation_id,
                None,
                40,
                32,
            )
            .unwrap();
        assert_eq!(history.messages.len(), 4);
        assert_eq!(history.messages[3].author.display_name, "Phone AI");
        assert!(
            history
                .messages
                .iter()
                .all(|message| message.author.avatar_data_url.is_none())
        );
        assert!(client.query_one("SELECT count(*)=0 FROM yichen_server.conversation_messages WHERE workspace_id=$1
            AND (author_role_id IS NOT NULL OR author_role_label IS NOT NULL OR author_role_kind IS NOT NULL)",&[&scope.scope_id]).unwrap().get::<_,bool>(0));
        eprintln!(
            "pdi-c stage=personal_scopes_full_native_mapping_profiles_atomic_publish_exact_ack_ai_receipts_passed"
        );
        let mut client = prepare_server(client, &session.workspace_id);
        client.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,created_at_unix_ms,updated_at_unix_ms)
            VALUES ($1,$2,'public_room',40,40)",&[&server_read.thread_id,&session.workspace_id]).unwrap();
        client.execute("INSERT INTO yichen_server.conversation_messages(message_id,workspace_id,thread_id,author_member_id,author_display_name,
            author_role_id,author_role_label,author_role_kind,body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms)
            VALUES ($1,$2,$3,$2,'Original Name','core_administrator','Original Role','core_administrator','Original Server History',1,1,40)",
            &[&"f".repeat(32),&session.workspace_id,&server_read.thread_id]).unwrap();
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,
            created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES ($1,$2,$3,$2,$4,$5,1,'active',40,40,100000,100000)",
            &[&session.session_id,&session.workspace_id,&"2".repeat(32),&"5".repeat(64),&"7".repeat(32)]).unwrap();
        let server_history = store.messages(&server_read).unwrap();
        assert_eq!(
            server_history.messages[0].author_role_label,
            "Original Role"
        );
        assert!(
            store
                .personal_history(&human, &NativeFixture, &server_read.thread_id, None, 40, 60)
                .is_err()
        );
        let mut cross = server_read.clone();
        cross.thread_id = scope.public_conversation_id.clone();
        assert!(store.messages(&cross).is_err());
        assert_eq!(
            client
                .query_one(
                    "SELECT count(*) FROM yichen_server.conversation_scopes",
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            2
        );
        client
            .execute(
                "DELETE FROM yichen_server.workspaces WHERE workspace_id=$1",
                &[&session.workspace_id],
            )
            .unwrap();
        assert_eq!(
            client
                .query_one(
                    "SELECT workspace_id FROM yichen_server.conversation_scopes",
                    &[]
                )
                .unwrap()
                .get::<_, String>(0),
            scope.scope_id
        );
        assert_eq!(
            store
                .personal_history(
                    &human,
                    &NativeFixture,
                    &scope.public_conversation_id,
                    None,
                    40,
                    61
                )
                .unwrap()
                .messages
                .len(),
            4
        );
        eprintln!(
            "pdi-c stage=fresh_personal_plus_original_server_role_isolation_and_history_delete_lifecycle_passed"
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop only approved synthetic fixture");
    eprintln!("pdi-c stage=manager_stopped");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "SQL diagnostic only in explicitly approved stopped synthetic a02/c database"]
fn personal_profile_sql_diagnostic_in_approved_stopped_a02() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_PG_ROOT").expect("approved root"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        root,
        repo.join(".validation/pdi-20261017/pg-c-20261017-a02")
            .canonicalize()
            .unwrap()
    );
    let cluster = root.join("Data").canonicalize().unwrap();
    assert!(cluster.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(cluster.join("PG_VERSION"))
            .unwrap()
            .trim(),
        "17"
    );
    assert!(!cluster.join("postmaster.pid").exists());
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    eprintln!(
        "pdi-c diagnostic manager_started={:?}",
        manager.start().unwrap()
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("c".repeat(32)).unwrap();
        let mut client = catalog.connect(&DatabaseTarget::workspace(&key)).unwrap();
        let scope:String=client.query_one("SELECT workspace_id FROM yichen_server.conversation_scopes WHERE scope_kind='personal'",&[]).unwrap().get(0);
        let ai_prepare=client.prepare("INSERT INTO yichen_server.conversation_actors
            (workspace_id,actor_id,actor_kind,native_person_id,native_device_id,native_source_workspace_id,native_principal_id)
            VALUES ($1,$2,'ai',$3,$4,$5,$6)");
        let delivery_prepare = client.prepare(
            "INSERT INTO yichen_server.conversation_guest_ai_deliveries
            (workspace_id,actor_id,message_id,thread_id,workspace_event_sequence,event_id)
            VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        );
        eprintln!(
            "pdi-c exact synthetic SQL prepare ai_error={:?} delivery_error={:?}",
            ai_prepare.as_ref().err(),
            delivery_prepare.as_ref().err()
        );
        assert!(
            ai_prepare.is_ok() && delivery_prepare.is_ok(),
            "both new native source statements must type-check"
        );
        let mut tx = client.transaction().unwrap();
        let candidate = "6".repeat(32);
        let person = "a".repeat(64);
        let device = "c".repeat(32);
        let source = "phone-local";
        tx.execute("INSERT INTO yichen_server.conversation_actors
            (workspace_id,actor_id,actor_kind,native_person_id,native_device_id,native_source_workspace_id,native_principal_id)
            VALUES ($1,$2,'ai',$3,$4,$5,$6)",
            &[&scope,&candidate,&person,&device,&source,&candidate]).expect("exact synthetic native AI insert SQL");
        eprintln!("pdi-c diagnostic native_ai_insert=passed");
        let request = profile("r1", "Phone AI");
        let fingerprint = digest(&serde_json::to_value(&request).unwrap());
        tx.execute("INSERT INTO yichen_server.conversation_native_profile_revisions
            (workspace_id,actor_id,profile_revision,profile_fingerprint) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            &[&scope,&candidate,&request.revision,&fingerprint]).expect("exact synthetic revision SQL");
        tx.execute("INSERT INTO yichen_server.conversation_native_profiles
            (workspace_id,actor_id,profile_revision,profile_fingerprint,display_name,avatar_data_url,updated_at_unix_ms)
            VALUES ($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (workspace_id,actor_id) DO UPDATE
            SET profile_revision=EXCLUDED.profile_revision,profile_fingerprint=EXCLUDED.profile_fingerprint,
                display_name=EXCLUDED.display_name,avatar_data_url=EXCLUDED.avatar_data_url,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
            &[&scope,&candidate,&request.revision,&fingerprint,&request.display_name,&request.avatar_data_url,&12_i64])
            .expect("exact synthetic profile SQL");
        eprintln!("pdi-c diagnostic profile_sql=passed_rolled_back");
        tx.rollback().unwrap();
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop exact owned diagnostic manager");
    eprintln!("pdi-c diagnostic manager_stopped");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "last focused Server regression in explicitly approved a02/c; no initdb or migration replay"]
fn original_server_send_framework_and_group_kernel_in_approved_stopped_a02() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_PG_ROOT").expect("approved root"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        root,
        repo.join(".validation/pdi-20261017/pg-c-20261017-a02")
            .canonicalize()
            .unwrap()
    );
    let cluster = root.join("Data").canonicalize().unwrap();
    assert!(cluster.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(cluster.join("PG_VERSION"))
            .unwrap()
            .trim(),
        "17"
    );
    assert!(!cluster.join("postmaster.pid").exists());
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let session = ServerConversationSessionRequest {
        workspace_id: "1".repeat(32),
        session_id: "8".repeat(32),
        member_id: "1".repeat(32),
        session_policy_generation: 1,
    };
    session.validate().unwrap();
    let send = ServerConversationMessageSendRequest {
        session: session.clone(),
        mutation_id: "a".repeat(32),
        target: ServerConversationMessageTarget::PublicRoom,
        reply_to_message_id: None,
        body_text: "Original Server send kernel".into(),
        created_at_unix_ms: 100,
    };
    send.validate().unwrap();
    let idem = |key: char| IdempotencyContext {
        key: key.to_string().repeat(32),
        request_fingerprint: key.to_string().repeat(64),
        scope: WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION.into(),
    };
    idem('a').validate().unwrap();
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    eprintln!(
        "pdi-c server_regression manager_started={:?}",
        manager.start().unwrap()
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("c".repeat(32)).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let mut client = catalog.connect(&target).unwrap();
        assert_eq!(
            client
                .query_one("SELECT count(*) FROM yichen_server.workspaces", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        let personal_count: i64 = client
            .query_one(
                "SELECT count(*) FROM yichen_server.conversation_messages",
                &[],
            )
            .unwrap()
            .get(0);
        client = prepare_server(client, &session.workspace_id);
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,
            created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES ($1,$2,$3,$2,$4,$5,1,'active',90,90,100000,100000)",
            &[&session.session_id,&session.workspace_id,&"2".repeat(32),&"5".repeat(64),&"7".repeat(32)]).unwrap();
        let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let (sent, _) = store.send_idempotent(&send, &idem('a'), 10000).unwrap();
        assert_eq!(sent.message.author_member_id, session.member_id);
        assert_eq!(sent.message.author_role_id, "core_administrator");
        assert_eq!(
            store.send_idempotent(&send, &idem('a'), 10000).unwrap().0,
            sent
        );
        client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.beichen_chat'",
            &[&session.workspace_id]).unwrap();
        let ai = store
            .synchronize_framework_actor(&session.workspace_id, "Original Framework AI", None, 101)
            .unwrap();
        assert!(ai.enabled);
        let ai_message = store
            .publish_framework_reply(
                &session.workspace_id,
                &sent.thread.thread_id,
                "original-framework-response",
                "Original framework reply",
                102,
            )
            .unwrap();
        assert_eq!(
            store
                .publish_framework_reply(
                    &session.workspace_id,
                    &sent.thread.thread_id,
                    "original-framework-response",
                    "Original framework reply",
                    103
                )
                .unwrap(),
            ai_message
        );
        let group = ServerConversationGroupCreateRequest {
            session: session.clone(),
            mutation_id: "b".repeat(32),
            display_name: "Original Group".into(),
            member_ids: vec![ai.actor_id.clone()],
            created_at_unix_ms: 104,
        };
        group.validate().unwrap();
        let (group, _) = store
            .create_group_idempotent(&group, &idem('b'), 10000)
            .unwrap();
        assert_eq!(group.member_count, 2);
        let group_send = ServerConversationMessageSendRequest {
            session: session.clone(),
            mutation_id: "c".repeat(32),
            target: ServerConversationMessageTarget::Group {
                thread_id: group.thread_id.clone(),
            },
            reply_to_message_id: None,
            body_text: "Original group body".into(),
            created_at_unix_ms: 105,
        };
        group_send.validate().unwrap();
        store
            .send_idempotent(&group_send, &idem('c'), 10000)
            .unwrap();
        store
            .publish_framework_reply(
                &session.workspace_id,
                &group.thread_id,
                "original-group-framework-response",
                "Original group AI reply",
                106,
            )
            .unwrap();
        client.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,
            group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id)
            VALUES ($1,$2,$3,$4,'Other Administrator','member','active','[]',1,90,90,'administrator')",
            &[&"4".repeat(32),&session.workspace_id,&"2".repeat(32),&"9".repeat(64)]).unwrap();
        let other = ServerConversationSessionRequest {
            workspace_id: session.workspace_id.clone(),
            session_id: "7".repeat(32),
            member_id: "4".repeat(32),
            session_policy_generation: 1,
        };
        other.validate().unwrap();
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,
            created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES ($1,$2,$3,$4,$5,$6,1,'active',90,90,100000,100000)",
            &[&other.session_id,&other.workspace_id,&"2".repeat(32),&other.member_id,&"9".repeat(64),&"6".repeat(32)]).unwrap();
        let other_read = ServerConversationMessagesRequest {
            session: other.clone(),
            thread_id: group.thread_id.clone(),
            before_thread_sequence: None,
            limit: 10,
            now_unix_ms: 107,
        };
        other_read.validate().unwrap();
        assert_eq!(
            store.messages(&other_read).unwrap_err().kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let forbidden = ServerConversationGroupDissolveRequest {
            session: other.clone(),
            mutation_id: "d".repeat(32),
            thread_id: group.thread_id.clone(),
            dissolved_at_unix_ms: 108,
        };
        forbidden.validate().unwrap();
        assert_eq!(
            store
                .dissolve_group_idempotent(
                    &forbidden,
                    ServerConversationGroupAuthority::Creator,
                    &idem('d'),
                    10000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        assert_eq!(
            store
                .dissolve_group_idempotent(
                    &forbidden,
                    ServerConversationGroupAuthority::LocalHost,
                    &idem('d'),
                    10000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
        let management = ServerConversationGroupsListRequest {
            session: other,
            after_thread_id: None,
            limit: 10,
            now_unix_ms: 108,
        };
        management.validate().unwrap();
        assert!(
            store
                .manage_groups(&management, ServerConversationGroupAuthority::LocalHost)
                .is_err()
        );
        let dissolve = ServerConversationGroupDissolveRequest {
            session: session.clone(),
            mutation_id: "e".repeat(32),
            thread_id: group.thread_id.clone(),
            dissolved_at_unix_ms: 109,
        };
        dissolve.validate().unwrap();
        store
            .dissolve_group_idempotent(
                &dissolve,
                ServerConversationGroupAuthority::Creator,
                &idem('e'),
                10000,
            )
            .unwrap();
        let history = store
            .messages(&ServerConversationMessagesRequest {
                session: session.clone(),
                thread_id: sent.thread.thread_id,
                before_thread_sequence: None,
                limit: 10,
                now_unix_ms: 110,
            })
            .unwrap();
        assert_eq!(history.messages.len(), 2);
        assert_eq!(history.messages[1].author_role_id, "framework");
        assert_eq!(client.query_one("SELECT author_kind FROM yichen_server.conversation_messages WHERE message_id=$1",&[&ai_message]).unwrap().get::<_,String>(0),"ai");
        client
            .execute(
                "DELETE FROM yichen_server.workspaces WHERE workspace_id=$1",
                &[&session.workspace_id],
            )
            .unwrap();
        assert_eq!(
            client
                .query_one(
                    "SELECT count(*) FROM yichen_server.conversation_messages",
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            personal_count
        );
        eprintln!(
            "pdi-c server_regression public_send_replay_framework_reply_groups_noncreator_admin_boundary_personal_isolation=passed"
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("normal stop exact owned Server regression fixture");
    eprintln!("pdi-c server_regression manager_stopped");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn seed_legacy_group_message_ledgers(client: &mut Client, workspace: &str) {
    let public = "9".repeat(32);
    let group = "e".repeat(32);
    let framework = "d".repeat(32);
    let guest = "6".repeat(32);
    client.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,
        group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id)
        VALUES ($1,$2,$3,$4,'Guest Owner','member','active','[]',1,3,3,'member')",
        &[&"3".repeat(32),&workspace,&"2".repeat(32),&"9".repeat(64)]).unwrap();
    for actor in [&framework, &guest] {
        client.execute("INSERT INTO yichen_server.conversation_actors(workspace_id,actor_id) VALUES ($1,$2)",&[&workspace,actor]).unwrap();
    }
    client.execute("INSERT INTO yichen_server.framework_connector(workspace_id,actor_id,display_name) VALUES ($1,$2,'Original Host AI')",&[&workspace,&framework]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_guest_ai(workspace_id,owner_member_id,source_workspace_id,actor_id,registered_person_id,
        registered_device_id,display_name,enabled,inbound_workspace_event_sequence,updated_at_unix_ms)
        VALUES ($1,$2,$3,$4,$5,$6,'Original Guest AI',false,0,3)",
        &[&workspace,&"3".repeat(32),&"4".repeat(32),&guest,&"9".repeat(64),&"6".repeat(32)]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_workspace_sequences(workspace_id,last_event_sequence) VALUES ($1,3)",&[&workspace]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,latest_thread_sequence,
        latest_workspace_event_sequence,created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,'public_room',2,3,3,3)",&[&public,&workspace]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_threads(thread_id,workspace_id,thread_kind,latest_thread_sequence,
        latest_workspace_event_sequence,created_at_unix_ms,updated_at_unix_ms) VALUES ($1,$2,'group',1,2,3,3)",&[&group,&workspace]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_groups(workspace_id,thread_id,display_name,creator_member_id,created_at_unix_ms)
        VALUES ($1,$2,'Preserved Group',$1,3)",&[&workspace,&group]).unwrap();
    for actor in [workspace, framework.as_str(), guest.as_str()] {
        client.execute("INSERT INTO yichen_server.conversation_group_members(workspace_id,thread_id,actor_id)
        VALUES ($1,$2,$3)",&[&workspace,&group,&actor]).unwrap();
    }
    client.execute("INSERT INTO yichen_server.conversation_messages(message_id,workspace_id,thread_id,author_member_id,author_display_name,
        author_role_id,author_role_label,author_role_kind,body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms)
        VALUES ($1,$2,$3,$2,'Frozen Human','core_administrator','Frozen Core','core_administrator','Preserved human',1,1,3)",
        &[&"f".repeat(32),&workspace,&public]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_messages(message_id,workspace_id,thread_id,author_member_id,author_display_name,
        author_role_id,author_role_label,author_role_kind,body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms)
        VALUES ($1,$2,$3,$4,'Frozen Guest','guest_framework','Frozen Guest Role','custom','Preserved guest',1,2,3)",
        &[&"7".repeat(32),&workspace,&group,&guest]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_messages(message_id,workspace_id,thread_id,author_member_id,author_display_name,
        author_role_id,author_role_label,author_role_kind,reply_to_message_id,body_text,thread_sequence,workspace_event_sequence,created_at_unix_ms)
        VALUES ($1,$2,$3,$4,'Frozen Host AI','framework','Frozen AI Role','custom',$5,'Preserved reply chain',2,3,3)",
        &[&"8".repeat(32),&workspace,&public,&framework,&"f".repeat(32)]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_read_cursors(workspace_id,thread_id,member_id,last_read_thread_sequence,updated_at_unix_ms)
        VALUES ($1,$2,$1,2,3)",&[&workspace,&public]).unwrap();
    client.execute("INSERT INTO yichen_server.framework_reply_receipts(workspace_id,response_id,message_id) VALUES ($1,'old-framework-response',$2)",&[&workspace,&"8".repeat(32)]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_guest_ai_deliveries(workspace_id,actor_id,message_id,thread_id,workspace_event_sequence)
        VALUES ($1,$2,$3,$4,1)",&[&workspace,&guest,&"f".repeat(32),&public]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_guest_ai_accepted_threads(workspace_id,actor_id,thread_id,accepted_workspace_event_sequence)
        VALUES ($1,$2,$3,1)",&[&workspace,&guest,&public]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_guest_ai_reply_receipts(workspace_id,actor_id,publication_id,message_id)
        VALUES ($1,$2,'old-guest-publication',$3)",&[&workspace,&guest,&"7".repeat(32)]).unwrap();
    client.execute("INSERT INTO yichen_server.conversation_guest_ai_status(workspace_id,actor_id,phase,updated_at_unix_ms)
        VALUES ($1,$2,'idle',3)",&[&workspace,&guest]).unwrap();
}

fn legacy_message_snapshot(client: &mut Client) -> String {
    client.query_one("SELECT jsonb_agg(to_jsonb(m)-ARRAY['author_kind','author_native_principal_id','author_source_device_id',
        'author_source_workspace_id','author_avatar_data_url'] ORDER BY message_id)::text FROM yichen_server.conversation_messages m",&[]).unwrap().get(0)
}

#[test]
#[ignore = "final migration30 checksum/deletion gate in approved a02 new d/e databases only"]
fn final_scope30_migration_and_dependency_order_in_approved_stopped_a02() {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_PG_ROOT").expect("approved root"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        root,
        repo.join(".validation/pdi-20261017/pg-c-20261017-a02")
            .canonicalize()
            .unwrap()
    );
    let cluster = root.join("Data").canonicalize().unwrap();
    assert!(cluster.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(cluster.join("PG_VERSION"))
            .unwrap()
            .trim(),
        "17"
    );
    assert!(!cluster.join("postmaster.pid").exists());
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let migrations = server_migration_set().unwrap();
    let previous = MigrationSet::new(
        migrations.module().clone(),
        migrations.migrations()[..29].to_vec(),
    )
    .unwrap();
    let keys = [
        WorkspaceDatabaseKey::new("d".repeat(32)).unwrap(),
        WorkspaceDatabaseKey::new("e".repeat(32)).unwrap(),
    ];
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    eprintln!(
        "pdi-c final_migration manager_started={:?}",
        manager.start().unwrap()
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        // Exact source-owned function only. The c DB registry is deliberately
        // not changed; this is a local fix of the known failed DELETE boundary.
        let mut c = catalog
            .connect(&DatabaseTarget::workspace(
                &WorkspaceDatabaseKey::new("c".repeat(32)).unwrap(),
            ))
            .unwrap();
        let personal_before: i64 = c
            .query_one(
                "SELECT count(*) FROM yichen_server.conversation_messages WHERE workspace_id<>$1",
                &[&"1".repeat(32)],
            )
            .unwrap()
            .get(0);
        let sql = include_str!("../src/conversation_scope_migration.sql");
        let marker = "CREATE FUNCTION yichen_server.retire_server_conversation_scope()";
        assert_eq!(sql.matches(marker).count(), 1);
        let start = sql.find(marker).unwrap();
        let end = start
            + sql[start..]
                .find("CREATE TRIGGER retire_server_conversation_scope")
                .unwrap();
        let replacement =
            sql[start..end].replacen("CREATE FUNCTION", "CREATE OR REPLACE FUNCTION", 1);
        c.batch_execute(&replacement).unwrap();
        assert_eq!(
            c.execute(
                "DELETE FROM yichen_server.workspaces WHERE workspace_id=$1",
                &[&"1".repeat(32)]
            )
            .unwrap(),
            1
        );
        assert_eq!(
            c.query_one(
                "SELECT count(*) FROM yichen_server.conversation_messages",
                &[]
            )
            .unwrap()
            .get::<_, i64>(0),
            personal_before
        );
        eprintln!("pdi-c final_migration c_known_delete_repair=passed registry_not_rewritten");
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(
                catalog.ensure_workspace_database(key).unwrap(),
                yichen_postgres_runtime::DatabaseProvisionOutcome::Created
            );
            let target = DatabaseTarget::workspace(key);
            if index == 0 {
                catalog.apply_migrations(&target, &previous).unwrap();
            } else {
                assert_eq!(
                    catalog
                        .apply_migrations(&target, &migrations)
                        .unwrap()
                        .applied_versions
                        .len(),
                    30
                );
            }
            let mut client = prepare_server(catalog.connect(&target).unwrap(), &"1".repeat(32));
            seed_legacy_group_message_ledgers(&mut client, &"1".repeat(32));
            let messages = legacy_message_snapshot(&mut client);
            let constraints = constraint_snapshot(&mut client);
            let roles:String=client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY role_id)::text FROM yichen_server.server_roles r",&[]).unwrap().get(0);
            let rooms:String=client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY actor_id)::text FROM yichen_server.pixel_room_system_presence r",&[]).unwrap().get(0);
            if index == 0 {
                let mut failed = migrations.migrations()[..29].to_vec();
                failed.push(
                    MigrationDefinition::new(
                        30,
                        format!(
                            "{}\n SELECT * FROM pdi_intentionally_missing_relation;",
                            sql
                        ),
                    )
                    .unwrap(),
                );
                assert!(
                    catalog
                        .apply_migrations(
                            &target,
                            &MigrationSet::new(migrations.module().clone(), failed).unwrap()
                        )
                        .is_err()
                );
                assert!(
                    client
                        .query_one(
                            "SELECT to_regclass('yichen_server.conversation_scopes') IS NULL",
                            &[]
                        )
                        .unwrap()
                        .get::<_, bool>(0)
                );
                assert_eq!(
                    catalog
                        .apply_migrations(&target, &migrations)
                        .unwrap()
                        .applied_versions,
                    vec![30]
                );
                assert_eq!(messages, legacy_message_snapshot(&mut client));
                assert_eq!(constraints, constraint_snapshot(&mut client));
                assert_eq!(roles,client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY role_id)::text FROM yichen_server.server_roles r",&[]).unwrap().get::<_,String>(0));
                assert_eq!(rooms,client.query_one("SELECT jsonb_agg(to_jsonb(r) ORDER BY actor_id)::text FROM yichen_server.pixel_room_system_presence r",&[]).unwrap().get::<_,String>(0));
            }
            assert!(
                catalog
                    .apply_migrations(&target, &migrations)
                    .unwrap()
                    .applied_versions
                    .is_empty()
            );
            assert_eq!(client.query_one("SELECT checksum FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server' AND version=30",&[]).unwrap().get::<_,String>(0),migrations.migrations()[29].checksum());
            let principal = PersonalConversationPrincipal::from_native_authority(
                PersonalConversationHostBinding::from_native_profile(
                    "a".repeat(64),
                    "b".repeat(32),
                    "local".into(),
                    key.as_str().into(),
                )
                .unwrap(),
                "a".repeat(64),
                "c".repeat(32),
                "phone-local".into(),
                "d".repeat(64),
                "f".repeat(32),
                1,
            )
            .unwrap();
            let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
            let personal = store
                .personal_initialize(&principal, &NativeFixture, 20)
                .unwrap();
            assert_eq!(
                client
                    .query_one(
                        "SELECT count(*) FROM yichen_server.conversation_scopes",
                        &[]
                    )
                    .unwrap()
                    .get::<_, i64>(0),
                2
            );
            assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE author_avatar_data_url IS NULL",&[]).unwrap().get::<_,i64>(0),3);
            client
                .execute(
                    "DELETE FROM yichen_server.workspaces WHERE workspace_id=$1",
                    &[&"1".repeat(32)],
                )
                .unwrap();
            assert_eq!(
                client
                    .query_one(
                        "SELECT workspace_id FROM yichen_server.conversation_scopes",
                        &[]
                    )
                    .unwrap()
                    .get::<_, String>(0),
                personal.scope_id
            );
            assert_eq!(
                client
                    .query_one(
                        "SELECT count(*) FROM yichen_server.conversation_messages",
                        &[]
                    )
                    .unwrap()
                    .get::<_, i64>(0),
                0
            );
            assert_eq!(
                client
                    .query_one(
                        "SELECT count(*) FROM yichen_server.conversation_guest_ai_deliveries",
                        &[]
                    )
                    .unwrap()
                    .get::<_, i64>(0),
                0
            );
            assert!(
                store
                    .personal_directory(&principal, &NativeFixture, None, 40, 21)
                    .unwrap()
                    .contacts
                    .is_empty()
            );
            eprintln!(
                "pdi-c final_migration index={index} final_checksum_history_roles_other_fk_rollback_repeat_group_and_ledger_delete_personal_survival=passed"
            );
        }
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("normal stop final exact owned migration gate");
    eprintln!("pdi-c final_migration manager_stopped");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
