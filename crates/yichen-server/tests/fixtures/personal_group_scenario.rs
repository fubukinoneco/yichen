use super::*;

fn reference(principal: &PersonalConversationPrincipal) -> PersonalConversationParticipantRef {
    PersonalConversationParticipantRef {
        actor_kind: PersonalConversationActorKind::Human,
        actor_id: principal.native_principal_id().into(),
        source_device_id: principal.device_id().into(),
        source_workspace_id: principal.source_workspace_id().into(),
    }
}

fn group_id(receipt: &PersonalConversationGroupReceipt) -> String {
    match receipt {
        PersonalConversationGroupReceipt::Created { group, .. } => group.conversation_id.clone(),
        _ => panic!("expected created group"),
    }
}

#[test]
#[ignore = "approved stopped a02 only; two new exact 31/32 repeated hexadecimal workspace keys"]
fn personal_named_groups_scope31_in_approved_stopped_a02() {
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
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        runtime,
        repo.join("build/yichen-r14-20261017-a04/runtime/postgresql")
            .canonicalize()
            .unwrap()
    );
    let keys = [
        WorkspaceDatabaseKey::new("31".repeat(16)).unwrap(),
        WorkspaceDatabaseKey::new("32".repeat(16)).unwrap(),
    ];
    let migrations = server_migration_set().unwrap();
    assert_eq!(migrations.migrations().len(), 31);
    let previous = MigrationSet::new(
        migrations.module().clone(),
        migrations.migrations()[..30].to_vec(),
    )
    .unwrap();
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    eprintln!("pdi-groups manager_started={:?}", manager.start().unwrap());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        for key in &keys {
            assert!(
                !catalog
                    .database_exists(&DatabaseTarget::workspace(key))
                    .unwrap()
            );
        }
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(
                catalog.ensure_workspace_database(key).unwrap(),
                yichen_postgres_runtime::DatabaseProvisionOutcome::Created
            );
            let target = DatabaseTarget::workspace(key);
            if index == 0 {
                catalog.apply_migrations(&target, &previous).unwrap();
                let mut client = prepare_server(catalog.connect(&target).unwrap(), &"1".repeat(32));
                seed_legacy_group_message_ledgers(&mut client, &"1".repeat(32));
                let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
                let host = native('b', "local", '9');
                let scope = store
                    .personal_initialize(&host, &NativeFixture, 10)
                    .unwrap();
                client.execute("INSERT INTO yichen_server.conversation_messages
                    (message_id,workspace_id,thread_id,author_member_id,author_display_name,body_text,thread_sequence,
                     workspace_event_sequence,created_at_unix_ms,author_kind,author_native_principal_id,
                     author_source_device_id,author_source_workspace_id)
                    VALUES ($1,$2,$3,$4,'Frozen v30 Human','Original v30 message',1,1,10,'human',$5,$6,'local')",
                    &[&"5".repeat(32),&scope.scope_id,&scope.public_conversation_id,&scope.human_actor_id,
                      &host.native_principal_id(),&host.device_id()]).unwrap();
                client.execute("INSERT INTO yichen_server.conversation_mutation_receipts
                    (workspace_id,actor_id,native_source_workspace_id,native_principal_id,mutation_id,request_fingerprint,message_id)
                    VALUES ($1,$2,'local',$3,'original-v30-mutation',$4,$5)",
                    &[&scope.scope_id,&scope.human_actor_id,&host.native_principal_id(),&"c".repeat(64),&"5".repeat(32)]).unwrap();
                let history = legacy_message_snapshot(&mut client);
                let constraints = constraint_snapshot(&mut client);
                let groups:String=client.query_one("SELECT jsonb_agg(to_jsonb(g) ORDER BY thread_id)::text FROM yichen_server.conversation_groups g",&[]).unwrap().get(0);
                let mut fault = previous.migrations().to_vec();
                fault.push(
                    MigrationDefinition::new(
                        31,
                        format!(
                            "{}\nSELECT * FROM pdi_groups_missing_relation;",
                            include_str!("../../src/conversation_group_receipts_migration.sql")
                        ),
                    )
                    .unwrap(),
                );
                assert!(
                    catalog
                        .apply_migrations(
                            &target,
                            &MigrationSet::new(migrations.module().clone(), fault).unwrap()
                        )
                        .is_err()
                );
                assert_eq!(client.query_one("SELECT count(*) FROM information_schema.columns WHERE table_schema='yichen_server' AND table_name='conversation_mutation_receipts' AND column_name='mutation_operation'",&[]).unwrap().get::<_,i64>(0),0);
                assert_eq!(client.query_one("SELECT is_nullable FROM information_schema.columns WHERE table_schema='yichen_server' AND table_name='conversation_mutation_receipts' AND column_name='message_id'",&[]).unwrap().get::<_,String>(0),"NO");
                assert_eq!(client.query_one("SELECT max(version) FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server'",&[]).unwrap().get::<_,i32>(0),30);
                assert_eq!(legacy_message_snapshot(&mut client), history);
                assert_eq!(
                    catalog
                        .apply_migrations(&target, &migrations)
                        .unwrap()
                        .applied_versions,
                    vec![31]
                );
                assert!(
                    catalog
                        .apply_migrations(&target, &migrations)
                        .unwrap()
                        .applied_versions
                        .is_empty()
                );
                assert_eq!(legacy_message_snapshot(&mut client), history);
                assert_eq!(constraint_snapshot(&mut client), constraints);
                assert_eq!(client.query_one("SELECT jsonb_agg(to_jsonb(g) ORDER BY thread_id)::text FROM yichen_server.conversation_groups g",&[]).unwrap().get::<_,String>(0),groups);
                assert_eq!(client.query_one("SELECT mutation_operation FROM yichen_server.conversation_mutation_receipts WHERE mutation_id='original-v30-mutation'",&[]).unwrap().get::<_,String>(0),"message.publish");
                assert!(
                    matches!(store.personal_receipt(&host,&NativeFixture,"original-v30-mutation",20).unwrap(),
                    PersonalConversationReceipt::Published{message,..} if message.body=="Original v30 message")
                );
                server_group_regression_after31(&mut client, &store);
                eprintln!(
                    "pdi-groups v30_to31_fault_rollback_repeat_old_message_receipt_server_group_roles_and_other_fk=passed"
                );
            } else {
                assert_eq!(
                    catalog
                        .apply_migrations(&target, &migrations)
                        .unwrap()
                        .applied_versions
                        .len(),
                    31
                );
                let mut client = catalog.connect(&target).unwrap();
                let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
                let host = native('b', "local", '9');
                let phone = native('c', "remote-native-source", '8');
                let outsider = native('d', "other-source", '7');
                let host_scope = store
                    .personal_initialize(&host, &NativeFixture, 10)
                    .unwrap();
                store
                    .personal_initialize(&phone, &NativeFixture, 11)
                    .unwrap();
                store
                    .personal_initialize(&outsider, &NativeFixture, 12)
                    .unwrap();
                let mut ai_refs = vec![];
                for (principal, name) in [
                    (&host, "Host AI"),
                    (&phone, "Phone AI"),
                    (&outsider, "Off AI"),
                ] {
                    let registered = store
                        .personal_profile_publish(
                            principal,
                            &NativeFixture,
                            &PersonalConversationProfilePublish {
                                revision: "group-fixture-v1".into(),
                                display_name: name.into(),
                                avatar_data_url: None,
                            },
                            13,
                        )
                        .unwrap();
                    ai_refs.push(PersonalConversationParticipantRef {
                        actor_kind: PersonalConversationActorKind::Ai,
                        actor_id: registered.actor_id,
                        source_device_id: principal.device_id().into(),
                        source_workspace_id: principal.source_workspace_id().into(),
                    });
                }
                store
                    .personal_set_accepting(&host, &NativeFixture, true, 14)
                    .unwrap();
                store
                    .personal_set_accepting(&phone, &NativeFixture, true, 14)
                    .unwrap();
                let candidates = store
                    .personal_participants(&host, &NativeFixture, None, 40, 15)
                    .unwrap();
                assert_eq!(candidates.participants.len(), 6);
                assert!(
                    candidates
                        .participants
                        .iter()
                        .any(|p| p.participant == reference(&phone))
                );
                assert!(
                    candidates
                        .participants
                        .iter()
                        .any(|p| p.participant == ai_refs[2] && p.accepting == Some(false))
                );
                let mut request = PersonalConversationGroupCreate {
                    mutation_id: "named-group-1".into(),
                    display_name: "Computers and phone".into(),
                    participants: vec![reference(&phone), ai_refs[0].clone(), ai_refs[1].clone()],
                };
                let mut invalid = request.clone();
                invalid.participants = vec![ai_refs[2].clone()];
                assert_eq!(
                    store
                        .personal_create_group(&host, &NativeFixture, &invalid, 16)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                invalid.participants = vec![reference(&host)];
                assert_eq!(
                    store
                        .personal_create_group(&host, &NativeFixture, &invalid, 16)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::InvalidInput
                );
                invalid.participants = vec![ai_refs[0].clone()];
                invalid.participants[0].source_workspace_id = "wrong-source".into();
                assert_eq!(
                    store
                        .personal_create_group(&host, &NativeFixture, &invalid, 16)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                let barrier = Arc::new(Barrier::new(2));
                let mut workers = vec![];
                for _ in 0..2 {
                    let connection = catalog.connect(&target).unwrap();
                    let barrier = barrier.clone();
                    let principal = host.clone();
                    let request = request.clone();
                    workers.push(std::thread::spawn(move || {
                        let store = PostgresConversationStore::new(connection);
                        barrier.wait();
                        store
                            .personal_create_group(&principal, &NativeFixture, &request, 20)
                            .unwrap()
                    }));
                }
                let first = workers.remove(0).join().unwrap();
                assert_eq!(workers.remove(0).join().unwrap(), first);
                let conversation = group_id(&first);
                let fingerprint = request.request_fingerprint().unwrap();
                assert_eq!(
                    store
                        .personal_group_receipt(
                            &host,
                            &NativeFixture,
                            &request.mutation_id,
                            Some(&fingerprint),
                            21
                        )
                        .unwrap(),
                    first
                );
                assert_eq!(
                    store
                        .personal_group_receipt(
                            &host,
                            &NativeFixture,
                            &request.mutation_id,
                            Some(&"0".repeat(64)),
                            21
                        )
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::IdempotencyConflict
                );
                assert!(matches!(
                    store
                        .personal_group_receipt(
                            &phone,
                            &NativeFixture,
                            &request.mutation_id,
                            Some(&fingerprint),
                            21
                        )
                        .unwrap(),
                    PersonalConversationGroupReceipt::NotFound { .. }
                ));
                request.display_name = "Changed under same mutation".into();
                assert_eq!(
                    store
                        .personal_create_group(&host, &NativeFixture, &request, 21)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::IdempotencyConflict
                );
                request.display_name = "Computers and phone".into();
                assert_eq!(
                    store
                        .personal_publish(
                            &host,
                            &NativeFixture,
                            &publish(&host, &conversation, &request.mutation_id, "collision"),
                            21
                        )
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::IdempotencyConflict
                );
                let members = store
                    .personal_group_members(&phone, &NativeFixture, &conversation, None, 40, 22)
                    .unwrap();
                assert_eq!(members.participants.len(), 4);
                assert_eq!(members.creator, reference(&host));
                assert_eq!(
                    store
                        .personal_groups(&phone, &NativeFixture, None, 40, 22)
                        .unwrap()
                        .groups
                        .len(),
                    1
                );
                assert!(
                    store
                        .personal_groups(&outsider, &NativeFixture, None, 40, 22)
                        .unwrap()
                        .groups
                        .is_empty()
                );
                assert_eq!(
                    store
                        .personal_group_members(
                            &outsider,
                            &NativeFixture,
                            &conversation,
                            None,
                            40,
                            22
                        )
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                assert_eq!(
                    store
                        .personal_history(&outsider, &NativeFixture, &conversation, None, 40, 22)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                store
                    .personal_set_accepting(&outsider, &NativeFixture, true, 23)
                    .unwrap();
                let published = store
                    .personal_publish(
                        &phone,
                        &NativeFixture,
                        &publish(
                            &phone,
                            &conversation,
                            "group-human-body",
                            "@Host AI @Phone AI shared group",
                        ),
                        24,
                    )
                    .unwrap();
                let collision = PersonalConversationGroupCreate {
                    mutation_id: "group-human-body".into(),
                    display_name: "Cannot reuse message ID".into(),
                    participants: vec![ai_refs[1].clone()],
                };
                assert_eq!(
                    store
                        .personal_create_group(&phone, &NativeFixture, &collision, 24)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::IdempotencyConflict
                );
                let message_id = match published {
                    PersonalConversationReceipt::Published { message, .. } => message.message_id,
                    _ => unreachable!(),
                };
                assert_eq!(
                    store
                        .personal_issued_event_source(&host, &NativeFixture, &message_id, 24)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                let host_event = store
                    .personal_pull(&host, &NativeFixture, None, 40, 25)
                    .unwrap()
                    .events
                    .into_iter()
                    .find(|e| e.conversation.id == conversation)
                    .unwrap();
                assert_eq!(
                    store
                        .personal_issued_event_source(&phone, &NativeFixture, &message_id, 25)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                let phone_event = store
                    .personal_pull(&phone, &NativeFixture, None, 40, 25)
                    .unwrap()
                    .events
                    .into_iter()
                    .find(|e| e.conversation.id == conversation)
                    .unwrap();
                assert_eq!(host_event, phone_event);
                let source = store
                    .personal_issued_event_source(&phone, &NativeFixture, &phone_event.event_id, 25)
                    .unwrap();
                assert_eq!(source.event, phone_event);
                assert_eq!(source.person_id, phone.person_id());
                assert_eq!(source.device_id, phone.device_id());
                assert_eq!(source.source_workspace_id, phone.source_workspace_id());
                assert_eq!(
                    store
                        .personal_local_event_source(
                            &phone,
                            &NativeFixture,
                            &phone_event.event_id,
                            25
                        )
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                assert!(
                    store
                        .personal_pull(&outsider, &NativeFixture, None, 40, 25)
                        .unwrap()
                        .events
                        .is_empty()
                );
                assert_eq!(
                    store
                        .personal_issued_event_source(&outsider, &NativeFixture, &message_id, 25)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                let other_host = PersonalConversationPrincipal::from_native_authority(
                    PersonalConversationHostBinding::from_native_profile(
                        "a".repeat(64),
                        "e".repeat(32),
                        "other-host".into(),
                        "synthetic_database".into(),
                    )
                    .unwrap(),
                    "a".repeat(64),
                    "e".repeat(32),
                    "other-host".into(),
                    "6".repeat(64),
                    "f".repeat(32),
                    1,
                )
                .unwrap();
                store
                    .personal_profile_publish(
                        &other_host,
                        &NativeFixture,
                        &PersonalConversationProfilePublish {
                            revision: "other-host-v1".into(),
                            display_name: "Other host AI".into(),
                            avatar_data_url: None,
                        },
                        25,
                    )
                    .unwrap();
                assert_eq!(
                    store
                        .personal_issued_event_source(&other_host, &NativeFixture, &message_id, 25)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                assert_eq!(
                    store
                        .personal_ai_publish(
                            &host,
                            &NativeFixture,
                            &ai_request("group-no-ack", &host_event),
                            26
                        )
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                store
                    .personal_ack(&host, &NativeFixture, &[host_event.event_id.clone()], 26)
                    .unwrap();
                store
                    .personal_stop_accepting(&host, &NativeFixture, 27)
                    .unwrap();
                assert_eq!(
                    store
                        .personal_issued_event_source(&host, &NativeFixture, &message_id, 27)
                        .unwrap()
                        .event,
                    host_event
                );
                assert!(matches!(
                    store
                        .personal_ai_publish(
                            &host,
                            &NativeFixture,
                            &ai_request("group-after-stop", &host_event),
                            28
                        )
                        .unwrap(),
                    PersonalConversationAiReceipt::Published { .. }
                ));
                store
                    .personal_ack(&phone, &NativeFixture, &[phone_event.event_id.clone()], 29)
                    .unwrap();
                store
                    .personal_ai_publish(
                        &phone,
                        &NativeFixture,
                        &ai_request("phone-group-reply", &phone_event),
                        30,
                    )
                    .unwrap();
                assert_eq!(
                    store
                        .personal_issued_event_source(
                            &phone,
                            &NativeFixture,
                            &phone_event.event_id,
                            30
                        )
                        .unwrap(),
                    source
                );
                let history = store
                    .personal_history(&phone, &NativeFixture, &conversation, None, 40, 31)
                    .unwrap();
                assert_eq!(history.messages.len(), 3);
                assert_eq!(
                    history
                        .messages
                        .iter()
                        .filter(|m| m.author.actor_kind == PersonalConversationActorKind::Ai)
                        .count(),
                    2
                );
                assert!(
                    store
                        .personal_group_members(&phone, &NativeFixture, &conversation, None, 40, 31)
                        .unwrap()
                        .participants
                        .iter()
                        .any(|p| p.participant == ai_refs[0] && p.accepting == Some(false))
                );
                let remote_create = PersonalConversationGroupCreate {
                    mutation_id: request.mutation_id.clone(),
                    display_name: "Remote creator group".into(),
                    participants: vec![ai_refs[1].clone()],
                };
                let remote = store
                    .personal_create_group(&phone, &NativeFixture, &remote_create, 32)
                    .unwrap();
                let remote_id = group_id(&remote);
                assert_eq!(
                    store
                        .personal_manage_groups(&host, &NativeFixture, None, 40, 33)
                        .unwrap()
                        .groups
                        .len(),
                    2
                );
                assert_eq!(
                    store
                        .personal_manage_groups(&phone, &NativeFixture, None, 40, 33)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                assert_eq!(
                    store
                        .personal_group_members(&host, &NativeFixture, &remote_id, None, 40, 33)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                assert_eq!(
                    store
                        .personal_history(&host, &NativeFixture, &remote_id, None, 40, 33)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                let dissolve = PersonalConversationGroupDissolve {
                    mutation_id: "dissolve-shared".into(),
                    conversation_id: conversation.clone(),
                };
                for authority in [
                    PersonalConversationGroupAuthority::Creator,
                    PersonalConversationGroupAuthority::LocalHost,
                ] {
                    assert_eq!(
                        store
                            .personal_dissolve_group(
                                &phone,
                                &NativeFixture,
                                &dissolve,
                                authority,
                                34
                            )
                            .unwrap_err()
                            .kind(),
                        ServerConversationErrorKind::AccessDenied
                    );
                }
                let done = store
                    .personal_dissolve_group(
                        &host,
                        &NativeFixture,
                        &dissolve,
                        PersonalConversationGroupAuthority::Creator,
                        35,
                    )
                    .unwrap();
                assert_eq!(
                    store
                        .personal_dissolve_group(
                            &host,
                            &NativeFixture,
                            &dissolve,
                            PersonalConversationGroupAuthority::Creator,
                            36
                        )
                        .unwrap(),
                    done
                );
                assert_eq!(
                    store
                        .personal_group_receipt(
                            &host,
                            &NativeFixture,
                            &request.mutation_id,
                            Some(&fingerprint),
                            36
                        )
                        .unwrap(),
                    first
                );
                assert!(
                    store
                        .personal_groups(&host, &NativeFixture, None, 40, 36)
                        .unwrap()
                        .groups
                        .is_empty()
                );
                assert_eq!(
                    store
                        .personal_history(&phone, &NativeFixture, &conversation, None, 40, 36)
                        .unwrap_err()
                        .kind(),
                    ServerConversationErrorKind::AccessDenied
                );
                let public = PersonalConversationGroupDissolve {
                    mutation_id: "cannot-dissolve-public".into(),
                    conversation_id: host_scope.public_conversation_id,
                };
                assert!(
                    store
                        .personal_dissolve_group(
                            &host,
                            &NativeFixture,
                            &public,
                            PersonalConversationGroupAuthority::LocalHost,
                            37
                        )
                        .is_err()
                );
                store
                    .personal_dissolve_group(
                        &host,
                        &NativeFixture,
                        &PersonalConversationGroupDissolve {
                            mutation_id: "native-manage".into(),
                            conversation_id: remote_id,
                        },
                        PersonalConversationGroupAuthority::LocalHost,
                        38,
                    )
                    .unwrap();
                let before=client.query_one("SELECT (SELECT count(*) FROM yichen_server.conversation_threads),(SELECT count(*) FROM yichen_server.conversation_groups),directory_revision FROM yichen_server.conversation_scopes WHERE workspace_id=$1",&[&host_scope.scope_id]).unwrap();
                client.batch_execute("CREATE FUNCTION yichen_server.pdi_group_test_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.mutation_id='fail-group' THEN RAISE EXCEPTION 'synthetic receipt failure'; END IF; RETURN NEW; END; $$; CREATE TRIGGER pdi_group_test_fault BEFORE INSERT ON yichen_server.conversation_mutation_receipts FOR EACH ROW EXECUTE FUNCTION yichen_server.pdi_group_test_fault();").unwrap();
                let failure = PersonalConversationGroupCreate {
                    mutation_id: "fail-group".into(),
                    display_name: "Must rollback".into(),
                    participants: vec![ai_refs[1].clone()],
                };
                assert!(
                    store
                        .personal_create_group(&host, &NativeFixture, &failure, 39)
                        .is_err()
                );
                let after=client.query_one("SELECT (SELECT count(*) FROM yichen_server.conversation_threads),(SELECT count(*) FROM yichen_server.conversation_groups),directory_revision FROM yichen_server.conversation_scopes WHERE workspace_id=$1",&[&host_scope.scope_id]).unwrap();
                for index in 0..3 {
                    assert_eq!(before.get::<_, i64>(index), after.get::<_, i64>(index));
                }
                client.batch_execute("DROP TRIGGER pdi_group_test_fault ON yichen_server.conversation_mutation_receipts; DROP FUNCTION yichen_server.pdi_group_test_fault();").unwrap();
                assert!(matches!(
                    store
                        .personal_group_receipt(&host, &NativeFixture, "fail-group", None, 40)
                        .unwrap(),
                    PersonalConversationGroupReceipt::NotFound { .. }
                ));
                let recovered = store
                    .personal_create_group(
                        &host,
                        &NativeFixture,
                        &PersonalConversationGroupCreate {
                            mutation_id: "after-fault".into(),
                            display_name: "Dissolve rollback proof".into(),
                            participants: vec![ai_refs[1].clone()],
                        },
                        41,
                    )
                    .unwrap();
                let recovered_id = group_id(&recovered);
                client.batch_execute("CREATE FUNCTION yichen_server.pdi_group_dissolve_test_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.mutation_id='fail-dissolve' THEN RAISE EXCEPTION 'synthetic dissolve receipt failure'; END IF; RETURN NEW; END; $$; CREATE TRIGGER pdi_group_dissolve_test_fault BEFORE INSERT ON yichen_server.conversation_mutation_receipts FOR EACH ROW EXECUTE FUNCTION yichen_server.pdi_group_dissolve_test_fault();").unwrap();
                let before_revision = store
                    .personal_groups(&host, &NativeFixture, None, 40, 42)
                    .unwrap()
                    .directory_revision;
                let failed_dissolve = PersonalConversationGroupDissolve {
                    mutation_id: "fail-dissolve".into(),
                    conversation_id: recovered_id.clone(),
                };
                assert!(
                    store
                        .personal_dissolve_group(
                            &host,
                            &NativeFixture,
                            &failed_dissolve,
                            PersonalConversationGroupAuthority::Creator,
                            43
                        )
                        .is_err()
                );
                assert_eq!(
                    store
                        .personal_groups(&host, &NativeFixture, None, 40, 44)
                        .unwrap()
                        .directory_revision,
                    before_revision
                );
                assert!(
                    store
                        .personal_group_members(&host, &NativeFixture, &recovered_id, None, 40, 44)
                        .is_ok()
                );
                assert!(matches!(
                    store
                        .personal_group_receipt(
                            &host,
                            &NativeFixture,
                            "fail-dissolve",
                            Some(&failed_dissolve.request_fingerprint().unwrap()),
                            44
                        )
                        .unwrap(),
                    PersonalConversationGroupReceipt::NotFound { .. }
                ));
                client.batch_execute("DROP TRIGGER pdi_group_dissolve_test_fault ON yichen_server.conversation_mutation_receipts; DROP FUNCTION yichen_server.pdi_group_dissolve_test_fault();").unwrap();
                assert_eq!(client.query_one("SELECT (SELECT count(*) FROM yichen_server.workspaces)+(SELECT count(*) FROM yichen_server.members)",&[]).unwrap().get::<_,i64>(0),0);
                eprintln!(
                    "pdi-groups fresh31_real_native_members_creator_permissions_multiai_exact_inbox_ack_stop_receipt_concurrency_conflict_and_create_dissolve_atomic_failure=passed"
                );
                eprintln!(
                    "pdi-groups issued_event_source_unissued_other_ai_scope_denied_ack_after_stop_read_native_host_only_preserved=passed"
                );
            }
            let mut client = catalog.connect(&target).unwrap();
            for version in [30_i32, 31_i32] {
                assert_eq!(client.query_one("SELECT checksum FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server' AND version=$1",&[&version]).unwrap().get::<_,String>(0),migrations.migrations()[(version-1) as usize].checksum());
            }
        }
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    eprintln!("pdi-groups manager_stopped={stopped:?}");
    stopped.expect("normal stop owned group fixture");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn server_group_regression_after31(client: &mut Client, store: &PostgresConversationStore) {
    let session = ServerConversationSessionRequest {
        workspace_id: "1".repeat(32),
        session_id: "4".repeat(32),
        member_id: "1".repeat(32),
        session_policy_generation: 1,
    };
    session.validate().unwrap();
    client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES ($1,$2,$3,$2,$4,$5,1,'active',90,90,100000,100000)",
        &[&session.session_id,&session.workspace_id,&"2".repeat(32),&"5".repeat(64),&"7".repeat(32)]).unwrap();
    client.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.beichen_chat'",&[&session.workspace_id]).unwrap();
    let ai = store
        .synchronize_framework_actor(&session.workspace_id, "Original Server AI", None, 100)
        .unwrap();
    let idem = |key: char| IdempotencyContext {
        key: key.to_string().repeat(32),
        request_fingerprint: key.to_string().repeat(64),
        scope: WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION.into(),
    };
    let request = ServerConversationGroupCreateRequest {
        session: session.clone(),
        mutation_id: "a".repeat(32),
        display_name: "Server remains Server".into(),
        member_ids: vec![ai.actor_id],
        created_at_unix_ms: 101,
    };
    request.validate().unwrap();
    let (group, _) = store
        .create_group_idempotent(&request, &idem('a'), 10000)
        .unwrap();
    assert_eq!(
        store
            .create_group_idempotent(&request, &idem('a'), 10000)
            .unwrap()
            .0,
        group
    );
    let (message, _) = store
        .send_idempotent(
            &ServerConversationMessageSendRequest {
                session: session.clone(),
                mutation_id: "b".repeat(32),
                target: ServerConversationMessageTarget::Group {
                    thread_id: group.thread_id.clone(),
                },
                reply_to_message_id: None,
                body_text: "Server group role snapshot".into(),
                created_at_unix_ms: 102,
            },
            &idem('b'),
            10000,
        )
        .unwrap();
    assert_eq!(message.message.author_role_id, "core_administrator");
    let other = ServerConversationSessionRequest {
        session_id: "5".repeat(32),
        member_id: "3".repeat(32),
        ..session.clone()
    };
    other.validate().unwrap();
    client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,1,'active',90,90,100000,100000)",
        &[&other.session_id,&other.workspace_id,&"2".repeat(32),&other.member_id,&"9".repeat(64),&"6".repeat(32)]).unwrap();
    for authority in [
        ServerConversationGroupAuthority::Creator,
        ServerConversationGroupAuthority::LocalHost,
    ] {
        assert_eq!(
            store
                .dissolve_group_idempotent(
                    &ServerConversationGroupDissolveRequest {
                        session: other.clone(),
                        mutation_id: "c".repeat(32),
                        thread_id: group.thread_id.clone(),
                        dissolved_at_unix_ms: 103
                    },
                    authority,
                    &idem('c'),
                    10000
                )
                .unwrap_err()
                .kind(),
            ServerConversationErrorKind::AccessDenied
        );
    }
    store
        .dissolve_group_idempotent(
            &ServerConversationGroupDissolveRequest {
                session,
                mutation_id: "d".repeat(32),
                thread_id: group.thread_id,
                dissolved_at_unix_ms: 104,
            },
            ServerConversationGroupAuthority::Creator,
            &idem('d'),
            10000,
        )
        .unwrap();
}

#[test]
#[ignore = "local revision follow-up only in approved stopped a02 exact existing 32 workspace database"]
fn participant_revision_changes_in_approved_stopped_a02_scope31() {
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
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        runtime,
        repo.join("build/yichen-r14-20261017-a04/runtime/postgresql")
            .canonicalize()
            .unwrap()
    );
    let key = WorkspaceDatabaseKey::new("32".repeat(16)).unwrap();
    let target = DatabaseTarget::workspace(&key);
    let migrations = server_migration_set().unwrap();
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    eprintln!(
        "pdi-groups-revision manager_started={:?}",
        manager.start().unwrap()
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        assert!(catalog.database_exists(&target).unwrap());
        let mut client = catalog.connect(&target).unwrap();
        assert_eq!(client.query_one("SELECT max(version) FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server'",&[]).unwrap().get::<_,i32>(0),31);
        assert_eq!(client.query_one("SELECT checksum FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server' AND version=31",&[]).unwrap().get::<_,String>(0),migrations.migrations()[30].checksum());
        let groups_before:String=client.query_one("SELECT jsonb_agg(to_jsonb(g) ORDER BY workspace_id,thread_id)::text FROM yichen_server.conversation_groups g",&[]).unwrap().get(0);
        let store = PostgresConversationStore::new(catalog.connect(&target).unwrap());
        let host = native('b', "local", '9');
        let source = native('1', "group-revision-only", '1');
        let before = store
            .personal_participants(&host, &NativeFixture, None, 40, 100)
            .unwrap();
        assert!(
            !before
                .participants
                .iter()
                .any(|p| p.participant == reference(&source))
        );
        let scope = store
            .personal_initialize(&source, &NativeFixture, 101)
            .unwrap();
        let human_added = store
            .personal_participants(&host, &NativeFixture, None, 40, 102)
            .unwrap();
        assert!(
            human_added.directory_revision.parse::<u64>().unwrap()
                > before.directory_revision.parse::<u64>().unwrap()
        );
        assert_eq!(
            human_added.participants.len(),
            before.participants.len() + 1
        );
        store
            .personal_initialize(&source, &NativeFixture, 103)
            .unwrap();
        assert_eq!(
            store
                .personal_participants(&host, &NativeFixture, None, 40, 104)
                .unwrap()
                .directory_revision,
            human_added.directory_revision
        );
        let registered = store
            .personal_profile_publish(
                &source,
                &NativeFixture,
                &PersonalConversationProfilePublish {
                    revision: "revision-only-v1".into(),
                    display_name: "Revision AI".into(),
                    avatar_data_url: None,
                },
                105,
            )
            .unwrap();
        let disabled = store
            .personal_participants(&host, &NativeFixture, None, 40, 106)
            .unwrap();
        store
            .personal_set_accepting(&source, &NativeFixture, true, 107)
            .unwrap();
        let enabled = store
            .personal_participants(&host, &NativeFixture, None, 40, 108)
            .unwrap();
        assert!(
            enabled.directory_revision.parse::<u64>().unwrap()
                > disabled.directory_revision.parse::<u64>().unwrap()
        );
        assert!(enabled.participants.iter().any(|p|p.participant.actor_id==registered.actor_id && p.accepting==Some(true)));
        let frontier=client.query_one("SELECT inbound_workspace_event_sequence FROM yichen_server.conversation_native_profiles WHERE workspace_id=$1 AND actor_id=$2",
            &[&scope.scope_id,&registered.actor_id]).unwrap().get::<_,i64>(0);
        let direct = store
            .personal_directory(&source, &NativeFixture, None, 40, 109)
            .unwrap()
            .contacts
            .into_iter()
            .find(|contact| contact.actor_id == registered.actor_id)
            .unwrap()
            .conversation_id;
        let mut first = publish(
            &source,
            &direct,
            "revision-first-body",
            "Only new fixture direct",
        );
        first.author.display_name = "Revision Human".into();
        let first_receipt = store
            .personal_publish(&source, &NativeFixture, &first, 110)
            .unwrap();
        let named = store
            .personal_participants(&host, &NativeFixture, None, 40, 111)
            .unwrap();
        assert!(
            named.directory_revision.parse::<u64>().unwrap()
                > enabled.directory_revision.parse::<u64>().unwrap()
        );
        assert!(
            named
                .participants
                .iter()
                .any(|p| p.participant == reference(&source)
                    && p.display_name.as_deref() == Some("Revision Human"))
        );
        let mut same = first.clone();
        same.mutation_id = "revision-second-body".into();
        same.body = "Same name, new body".into();
        store
            .personal_publish(&source, &NativeFixture, &same, 112)
            .unwrap();
        assert_eq!(
            store
                .personal_participants(&host, &NativeFixture, None, 40, 113)
                .unwrap()
                .directory_revision,
            named.directory_revision
        );
        assert_eq!(
            store
                .personal_publish(&source, &NativeFixture, &first, 114)
                .unwrap(),
            first_receipt
        );
        store
            .personal_set_accepting(&source, &NativeFixture, true, 115)
            .unwrap();
        assert_eq!(
            store
                .personal_participants(&host, &NativeFixture, None, 40, 116)
                .unwrap()
                .directory_revision,
            named.directory_revision
        );
        assert_eq!(client.query_one("SELECT inbound_workspace_event_sequence FROM yichen_server.conversation_native_profiles WHERE workspace_id=$1 AND actor_id=$2",
            &[&scope.scope_id,&registered.actor_id]).unwrap().get::<_,i64>(0),frontier);
        let mut renamed = first.clone();
        renamed.mutation_id = "revision-renamed-body".into();
        renamed.author.display_name = "Renamed Human".into();
        store
            .personal_publish(&source, &NativeFixture, &renamed, 117)
            .unwrap();
        let changed = store
            .personal_participants(&host, &NativeFixture, None, 40, 118)
            .unwrap();
        assert!(
            changed.directory_revision.parse::<u64>().unwrap()
                > named.directory_revision.parse::<u64>().unwrap()
        );
        assert!(
            changed
                .participants
                .iter()
                .any(|p| p.participant == reference(&source)
                    && p.display_name.as_deref() == Some("Renamed Human"))
        );
        let history = store
            .personal_history(&source, &NativeFixture, &direct, None, 40, 119)
            .unwrap();
        assert_eq!(history.messages[0].author.display_name, "Revision Human");
        assert_eq!(history.messages[2].author.display_name, "Renamed Human");
        store
            .personal_stop_accepting(&source, &NativeFixture, 120)
            .unwrap();
        let stopped = store
            .personal_participants(&host, &NativeFixture, None, 40, 121)
            .unwrap();
        assert!(
            stopped.directory_revision.parse::<u64>().unwrap()
                > changed.directory_revision.parse::<u64>().unwrap()
        );
        store
            .personal_stop_accepting(&source, &NativeFixture, 122)
            .unwrap();
        assert_eq!(
            store
                .personal_participants(&host, &NativeFixture, None, 40, 123)
                .unwrap()
                .directory_revision,
            stopped.directory_revision
        );
        assert_eq!(client.query_one("SELECT inbound_workspace_event_sequence FROM yichen_server.conversation_native_profiles WHERE workspace_id=$1 AND actor_id=$2",
            &[&scope.scope_id,&registered.actor_id]).unwrap().get::<_,i64>(0),frontier);
        assert_eq!(client.query_one("SELECT jsonb_agg(to_jsonb(g) ORDER BY workspace_id,thread_id)::text FROM yichen_server.conversation_groups g",&[]).unwrap().get::<_,String>(0),groups_before);
        eprintln!(
            "pdi-groups-revision new_human_accepting_name_changes_advance_repeat_values_do_not_frontier_and_frozen_snapshots_preserved_original_groups_unchanged=passed"
        );
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    eprintln!("pdi-groups-revision manager_stopped={stopped:?}");
    stopped.expect("normal stop owned revision fixture");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "read-only receipts in approved stopped a02 exact existing 32 workspace database"]
fn existing_remote_ai_receipt_host_binding_readonly_in_approved_stopped_a02_scope31() {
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
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .unwrap();
    assert_eq!(
        runtime,
        repo.join("build/yichen-r14-20261017-a04/runtime/postgresql")
            .canonicalize()
            .unwrap()
    );
    let target = DatabaseTarget::workspace(&WorkspaceDatabaseKey::new("32".repeat(16)).unwrap());
    let mut manager = PostgresProcessManager::new(
        runtime,
        cluster,
        BootstrapCredential::from_secret("c".repeat(64)).unwrap(),
    )
    .unwrap();
    eprintln!(
        "pdi-receipt-readonly manager_started={:?}",
        manager.start().unwrap()
    );
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        assert!(catalog.database_exists(&target).unwrap());
        let mut client = catalog.connect(&target).unwrap();
        client
            .batch_execute("SET default_transaction_read_only=on")
            .unwrap();
        assert_eq!(
            client
                .query_one("SHOW transaction_read_only", &[])
                .unwrap()
                .get::<_, String>(0),
            "on"
        );
        assert_eq!(client.query_one("SELECT max(version) FROM yichen_runtime.schema_migrations WHERE module_name='yichen.server'", &[]).unwrap().get::<_, i32>(0), 31);
        let host = native('b', "local", '9');
        let phone = native('c', "remote-native-source", '8');
        assert_ne!(host.device_id(), phone.device_id());
        assert_ne!(host.source_workspace_id(), phone.source_workspace_id());
        let scope: String = client
            .query_one(
                "SELECT workspace_id FROM yichen_server.conversation_scopes
             WHERE scope_kind='personal' AND host_person_id=$1 AND host_device_id=$2
               AND host_source_workspace_id='local' AND host_database_binding='synthetic_database'",
                &[&"a".repeat(64), &"b".repeat(32)],
            )
            .unwrap()
            .get(0);
        // Obtain the expected event independently of the AI publication receipt.
        let original = client.query_one(
            "SELECT m.message_id,m.thread_id,m.author_native_principal_id,m.author_display_name,
                m.body_text,m.created_at_unix_ms,t.thread_kind
             FROM yichen_server.conversation_mutation_receipts r
             JOIN yichen_server.conversation_messages m
               ON m.workspace_id=r.workspace_id AND m.message_id=r.message_id
             JOIN yichen_server.conversation_threads t
               ON t.workspace_id=m.workspace_id AND t.thread_id=m.thread_id
             WHERE r.workspace_id=$1 AND r.native_principal_id=$2
               AND r.native_source_workspace_id='remote-native-source'
               AND r.mutation_id='group-human-body' AND r.mutation_operation='message.publish'",
            &[&scope, &"8".repeat(64)],
        ).unwrap();
        assert_eq!(original.get::<_, String>(6), "group");
        let event = PersonalConversationEvent {
            event_id: original.get(0),
            actor: PersonalConversationEventActor {
                kind: "user".into(),
                account_id: original.get::<_, Option<String>>(2).unwrap(),
                display_name: original.get(3),
            },
            conversation: PersonalConversationEventThread {
                id: original.get(1),
                kind: "group".into(),
            },
            text: original.get(4),
            timestamp_ms: u64::try_from(original.get::<_, i64>(5)).unwrap(),
        };
        assert_eq!(event.actor.account_id, phone.native_principal_id());
        assert_eq!(event.text, "@Host AI @Phone AI shared group");
        let mut owner_client = catalog.connect(&target).unwrap();
        owner_client
            .batch_execute("SET default_transaction_read_only=on")
            .unwrap();
        let store = PostgresConversationStore::new(owner_client);
        for (caller, publication_id) in [(&host, "group-after-stop"), (&phone, "phone-group-reply")]
        {
            let expected = historical_versionless_ai_request(publication_id, &event);
            let row = client
                .query_one(
                    "SELECT r.request_fingerprint,r.publication_receipt_json,m.author_kind,
                    m.author_source_device_id,m.author_source_workspace_id,d.acknowledged_at_unix_ms
                 FROM yichen_server.conversation_guest_ai_reply_receipts r
                 JOIN yichen_server.conversation_actors a
                   ON a.workspace_id=r.workspace_id AND a.actor_id=r.actor_id
                 JOIN yichen_server.conversation_messages m
                   ON m.workspace_id=r.workspace_id AND m.message_id=r.message_id
                 JOIN yichen_server.conversation_guest_ai_deliveries d
                   ON d.workspace_id=r.workspace_id AND d.actor_id=r.actor_id AND d.event_id=$5
                 WHERE r.workspace_id=$1 AND a.actor_kind='ai' AND a.native_device_id=$2
                   AND a.native_source_workspace_id=$3 AND r.publication_id=$4",
                    &[
                        &scope,
                        &caller.device_id(),
                        &caller.source_workspace_id(),
                        &publication_id,
                        &event.event_id,
                    ],
                )
                .unwrap();
            assert_eq!(
                row.get::<_, Option<String>>(0).unwrap(),
                digest(&serde_json::to_value(&expected).unwrap())
            );
            let saved: PersonalConversationPublicationReceipt =
                serde_json::from_str(&row.get::<_, Option<String>>(1).unwrap()).unwrap();
            assert_eq!(saved.publication_id, publication_id);
            assert_eq!(saved.source_workspace_id, "local");
            assert_eq!(saved.source_device_id, "b".repeat(32));
            assert_eq!(saved.event_id, event.event_id);
            assert_eq!(saved.conversation_id, event.conversation.id);
            assert_eq!(saved.output_sha256, expected.output_sha256);
            assert_eq!(saved.receipt_id.len(), 32);
            assert!(
                saved
                    .receipt_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert_eq!(row.get::<_, String>(2), "ai");
            assert_eq!(
                row.get::<_, Option<String>>(3).as_deref(),
                Some(caller.device_id())
            );
            assert_eq!(
                row.get::<_, Option<String>>(4).as_deref(),
                Some(caller.source_workspace_id())
            );
            assert!(row.get::<_, Option<i64>>(5).is_some());
            assert_eq!(
                store
                    .personal_ai_receipt(caller, &NativeFixture, publication_id, 200)
                    .unwrap(),
                PersonalConversationAiReceipt::Published {
                    receipt: saved.clone()
                }
            );
            if publication_id == "phone-group-reply" {
                assert_ne!(saved.source_device_id, caller.device_id());
                assert_ne!(saved.source_workspace_id, caller.source_workspace_id());
            }
            eprintln!(
                "pdi-receipt-readonly publication={publication_id} host_workspace={} host_device={} caller_workspace={} caller_device={} event={} conversation={} output_sha256={} original_ack_and_api_readback=passed",
                saved.source_workspace_id,
                saved.source_device_id,
                caller.source_workspace_id(),
                caller.device_id(),
                saved.event_id,
                saved.conversation_id,
                saved.output_sha256
            );
        }
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    eprintln!("pdi-receipt-readonly manager_stopped={stopped:?}");
    stopped.expect("normal stop owned read-only receipt fixture");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
