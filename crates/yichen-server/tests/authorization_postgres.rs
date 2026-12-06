//! Run explicitly with YICHEN_POSTGRES_RUNTIME pointing to the prepared runtime.
//! Every database and all fixture files are isolated under a newly created temp root.
use std::{fs, path::PathBuf};

use yichen_contracts::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::*;

fn request(
    operation: &str,
    mutation: ServerAuthorizationMutation,
) -> ServerAuthorizationWriteRequest {
    ServerAuthorizationWriteRequest {
        operation_id: operation.into(),
        trace_id: "authorization.test".into(),
        mutation,
    }
}
fn grant(id: &str) -> ServerPermissionGrant {
    ServerPermissionGrant {
        permission_id: id.into(),
        definition_version: 1,
        security_epoch: 1,
    }
}
fn snapshot(ids: &[&str]) -> ServerAuthorizationSnapshot {
    ServerAuthorizationSnapshot {
        schema_version: 1,
        grants: ids.iter().map(|id| grant(id)).collect(),
        file_rules: vec![],
    }
}
fn template_write(
    group: &ServerAuthorizationGroup,
    ids: &[&str],
    operation: &str,
) -> ServerAuthorizationWriteRequest {
    request(
        operation,
        ServerAuthorizationMutation::SaveTemplate {
            group_id: group.group_id.clone(),
            expected_revision: group.revision,
            expected_template_revision: group.template_revision,
            template: snapshot(ids),
        },
    )
}

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime"]
fn authorization_real_postgres_copy_cas_atomic_overwrite_and_fence() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let temp = std::env::temp_dir().canonicalize().expect("temp");
    let nonce = yichen_identity::IdentityCrypto::new()
        .random_identifier::<16>()
        .expect("nonce");
    let root = temp.join(format!(
        "yichen-authorization-test-{}",
        nonce
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ));
    fs::create_dir(&root).expect("fresh owned root");
    let root = root.canonicalize().expect("root");
    assert!(root.starts_with(&temp) && root != temp);
    println!("Authorization isolated fixture retained: {}", root.display());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let databases = manager.database_catalog().expect("catalog");
        let workspace = "a".repeat(32);
        let key = WorkspaceDatabaseKey::new(workspace.clone()).expect("key");
        let target = DatabaseTarget::workspace(&key);
        databases.ensure_workspace_database(&key).expect("database");
        databases
            .apply_migrations(&target, &server_migration_set().expect("migrations"))
            .expect("schema");
        let server = "b".repeat(32);
        let owner_person = "e".repeat(64);
        let owner_device = "1".repeat(32);
        let workspace_store =
            PostgresServerStore::new(databases.connect(&target).expect("connect"));
        workspace_store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server.clone(),
                    display_name: "Authorization".into(),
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
            .expect("workspace");
        workspace_store.activate(&workspace, 2).expect("active");
        let mut client = workspace_store.into_client().expect("client");
        let native_member: String = client.query_one("SELECT member_id FROM yichen_server.members WHERE workspace_id=$1 AND role='owner' AND person_id=$2", &[&workspace,&owner_person]).expect("prepared native owner").get(0);
        let native_session = "8".repeat(32);
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,1,'active',10,10,9223372036854775807,9223372036854775807)", &[&native_session,&workspace,&server,&native_member,&owner_person,&owner_device]).expect("old native owner session");
        let sessions =
            PostgresSessionStore::new(databases.connect(&target).expect("session connect"));
        assert!(
            sessions
                .assert_shared_session(&workspace, &native_session)
                .is_err(),
            "native and historical owner sessions cannot cross shared transport"
        );
        assert!(
            sessions
                .establish_owner_local(&workspace, &owner_person, &owner_device, 100)
                .is_ok(),
            "native factory remains separate and usable"
        );
        let mut ids = vec![];
        let mut contexts = vec![];
        for index in 3_u64..=5 {
            let id = format!("{index:032x}");
            let person = format!("{index:064x}");
            let device = format!("{:032x}", index + 100);
            let session = format!("{:032x}", index + 200);
            client.execute("INSERT INTO yichen_server.members (member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Member','member','active','[\"all_members\"]',1,10,10,'member')", &[&id, &workspace, &server, &person]).expect("member");
            client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Device','desktop','allowed',10,$5)", &[&workspace, &id, &device, &"6".repeat(64), &person]).expect("device");
            client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,1,'active',10,10,9223372036854775807,9223372036854775807)", &[&session, &workspace, &server, &id, &person, &device]).expect("session");
            ids.push(id);
            contexts.push(
                SharedMemberContext::from_authenticated_session(workspace.clone(), session)
                    .expect("context"),
            );
        }
        let catalog =
            ServerAuthorizationCatalog::new(vec![], vec![]).expect("authorization catalog");
        let store = PostgresServerAuthorizationStore::new(
            databases.connect(&target).expect("authorization connect"),
            catalog.clone(),
        );
        let owner = TrustedLocalOwnerContext::from_trusted_host(
            workspace.clone(),
            owner_person,
            owner_device,
        )
        .expect("owner");
        let actor = ServerAuthorizationActor::LocalOwner(owner.clone());
        assert!(
            !store
                .management_snapshot(&actor, 100)
                .expect("explicit inactive state")
                .initialized
        );
        assert_eq!(
            store.groups(&actor, 100),
            Err(ServerAuthorizationError::NotInitialized)
        );
        let before_members: String = client.query_one("SELECT jsonb_agg(to_jsonb(m) ORDER BY member_id)::text FROM yichen_server.members m", &[]).expect("legacy snapshot").get(0);
        store
            .initialize(&owner, "initialize", "test", 100)
            .expect("initialize authorization");
        let after_members: String = client.query_one("SELECT jsonb_agg(to_jsonb(m) ORDER BY member_id)::text FROM yichen_server.members m", &[]).expect("unchanged legacy snapshot").get(0);
        assert_eq!(before_members, after_members);
        assert_eq!(store.lookup_operation_receipt(&actor, "initialize", 100).expect("owner receipt").expect("persisted").operation_id, "initialize");
        assert!(store.lookup_operation_receipt(&actor, "missing-operation", 100).expect("missing is not proof of no effect").is_none());
        assert!(
            !store
                .management_snapshot(&actor, 100)
                .expect("legacy remains staged")
                .active
        );
        assert_eq!(
            store
                .initialize(&owner, "initialize", "test", 101)
                .expect("replay")
                .operation_id,
            "initialize"
        );
        for (index, id) in ids.iter().enumerate() {
            store
                .write(
                    &actor,
                    &request(
                        &format!("join{index}"),
                        ServerAuthorizationMutation::JoinMember {
                            member_id: id.clone(),
                            group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                            expected_template_revision: 1,
                        },
                    ),
                    110,
                )
                .expect("join");
        }
        let groups = store.groups(&actor, 120).expect("groups");
        let users = groups
            .iter()
            .find(|g| g.group_id == SERVER_AUTHORIZATION_USER_GROUP)
            .expect("user group");
        store
            .write(
                &actor,
                &template_write(users, &[SERVER_FORUM_MANAGE], "template"),
                120,
            )
            .expect("save template only");
        let alice = store
            .load_member_authorization(&actor, &ids[0], 120)
            .expect("snapshot");
        assert!(alice.snapshot.grants.is_empty());
        assert_eq!(alice.revision, 1);
        let atomic = request(
            "outer-rollback",
            ServerAuthorizationMutation::EditMember {
                member_id: ids[0].clone(),
                expected_revision: 1,
                snapshot: snapshot_fn(&[SERVER_FORUM_MANAGE]),
            },
        );
        let mut domain = client.transaction().expect("joint domain transaction");
        assert!(
            store
                .lock_mutation_scope(&mut domain, &actor, &atomic, 120)
                .expect("lock before domain rows")
                .is_none()
        );
        domain.execute("UPDATE yichen_server.members SET display_name='Temporary' WHERE workspace_id=$1 AND member_id=$2", &[&workspace, &ids[0]]).expect("domain mutation");
        store
            .write_in_transaction(&mut domain, &actor, &atomic, 120)
            .expect("snapshot in same domain transaction");
        domain.rollback().expect("outer rollback");
        assert_eq!(
            store
                .load_member_authorization(&actor, &ids[0], 120)
                .expect("snapshot also rolled back")
                .revision,
            1
        );
        assert_eq!(client.query_one("SELECT display_name FROM yichen_server.members WHERE workspace_id=$1 AND member_id=$2", &[&workspace, &ids[0]]).expect("domain also rolled back").get::<_, String>(0), "Member");
        assert!(client.query_opt("SELECT operation_id FROM yichen_server.authorization_operations WHERE workspace_id=$1 AND operation_id='outer-rollback'", &[&workspace]).expect("no durable partial operation").is_none());
        let same = request(
            "same-group",
            ServerAuthorizationMutation::TransferMember {
                member_id: ids[0].clone(),
                expected_revision: 1,
                group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                expected_template_revision: 2,
            },
        );
        assert!(
            !store
                .write(&actor, &same, 120)
                .expect("same-group no effect")
                .changed
        );
        let preview = store
            .preview_overwrite(&actor, SERVER_AUTHORIZATION_USER_GROUP, "preview", 120)
            .expect("preview");
        assert_eq!(preview.members.len(), 3);
        store
            .write(
                &actor,
                &request(
                    "personal",
                    ServerAuthorizationMutation::EditMember {
                        member_id: ids[0].clone(),
                        expected_revision: 1,
                        snapshot: snapshot(&[SERVER_TRANSFER_VIEW_OWNER]),
                    },
                ),
                120,
            )
            .expect("personal edit");
        assert_eq!(
            store.write(
                &actor,
                &request(
                    "stale-preview",
                    ServerAuthorizationMutation::CommitOverwrite {
                        preview_id: "preview".into()
                    }
                ),
                120
            ),
            Err(ServerAuthorizationError::Conflict)
        );
        assert_eq!(
            store
                .load_member_authorization(&actor, &ids[1], 120)
                .expect("unmodified peer")
                .revision,
            1
        );
        let preview = store
            .preview_overwrite(
                &actor,
                SERVER_AUTHORIZATION_USER_GROUP,
                "fresh-preview",
                120,
            )
            .expect("fresh preview");
        // A server-side failure after an earlier member insert must roll back the whole overwrite.
        client.batch_execute(&format!("CREATE FUNCTION yichen_server.authorization_test_fault() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.member_id='{}' THEN RAISE EXCEPTION 'test fault'; END IF; RETURN NEW; END; $$; CREATE TRIGGER authorization_test_fault BEFORE INSERT ON yichen_server.authorization_snapshots FOR EACH ROW EXECUTE FUNCTION yichen_server.authorization_test_fault();", ids[1])).expect("inject owned fixture fault");
        let overwrite = request(
            "overwrite",
            ServerAuthorizationMutation::CommitOverwrite {
                preview_id: preview.preview_id.clone(),
            },
        );
        assert_eq!(
            store.write(&actor, &overwrite, 130),
            Err(ServerAuthorizationError::DatabaseFailure)
        );
        assert_eq!(
            store
                .load_member_authorization(&actor, &ids[0], 130)
                .expect("rolled back")
                .revision,
            2
        );
        assert_eq!(
            store
                .load_member_authorization(&actor, &ids[1], 130)
                .expect("rolled back peer")
                .revision,
            1
        );
        client.batch_execute("DROP TRIGGER authorization_test_fault ON yichen_server.authorization_snapshots; DROP FUNCTION yichen_server.authorization_test_fault();").expect("remove fixture fault");
        let receipt = store
            .write(&actor, &overwrite, 130)
            .expect("atomic overwrite");
        assert_eq!(receipt.members.len(), 3);
        assert_eq!(
            store
                .write(&actor, &overwrite, 131)
                .expect("durable replay"),
            receipt
        );
        let changed_payload = request(
            "overwrite",
            ServerAuthorizationMutation::CommitOverwrite {
                preview_id: "preview".into(),
            },
        );
        assert_eq!(
            store.write(&actor, &changed_payload, 131),
            Err(ServerAuthorizationError::IdempotencyConflict)
        );
        let restarted = PostgresServerAuthorizationStore::new(
            databases.connect(&target).expect("restart connection"),
            catalog,
        );
        assert_eq!(
            restarted
                .write(&actor, &overwrite, 132)
                .expect("restart replay"),
            receipt
        );
        let snapshot = store
            .load_member_authorization(&actor, &ids[0], 132)
            .expect("copied template");
        assert_eq!(snapshot.snapshot, preview.template);
        assert_eq!(snapshot.revision, 3);
        assert_eq!(
            store.write(
                &actor,
                &request(
                    "stale-cas",
                    ServerAuthorizationMutation::EditMember {
                        member_id: ids[0].clone(),
                        expected_revision: 2,
                        snapshot: ServerAuthorizationSnapshot::default()
                    }
                ),
                133
            ),
            Err(ServerAuthorizationError::Conflict)
        );
        let users = store
            .groups(&actor, 133)
            .expect("groups")
            .into_iter()
            .find(|g| g.group_id == SERVER_AUTHORIZATION_USER_GROUP)
            .expect("users");
        assert_eq!(
            store.write(
                &actor,
                &request(
                    "delete-nonempty",
                    ServerAuthorizationMutation::DeleteGroup {
                        group_id: users.group_id.clone(),
                        expected_revision: users.revision
                    }
                ),
                133
            ),
            Err(ServerAuthorizationError::GroupNotEmpty)
        );
        let mappings = ids
            .iter()
            .map(|member_id| {
                let current = store
                    .load_member_authorization(&actor, member_id, 139)
                    .expect("current");
                ServerAuthorizationMigrationMapping {
                    member_id: member_id.clone(),
                    group_id: current.group_id,
                    snapshot: current.snapshot,
                }
            })
            .collect();
        let plan = store
            .migration_dry_run(&owner, mappings, 139)
            .expect("dry run");
        store
            .activate_migration(&owner, &plan, "activate", "activation.test", 139)
            .expect("explicit activate");
        assert!(
            store
                .management_snapshot(&actor, 139)
                .expect("active state")
                .active
        );
        store
            .write(
                &actor,
                &request(
                    "delegate",
                    ServerAuthorizationMutation::EditMember {
                        member_id: ids[0].clone(),
                        expected_revision: 3,
                        snapshot: snapshot_fn(&[SERVER_AUTHORIZATION_MODIFY]),
                    },
                ),
                140,
            )
            .expect("delegate");
        let delegate = ServerAuthorizationActor::SharedMember(contexts[0].clone());
        assert_eq!(store.lookup_operation_receipt(&delegate, "delegate", 140), Err(ServerAuthorizationError::Denied), "a delegated manager cannot read the owner's receipt");
        let delegated_write = request("delegated-receipt", ServerAuthorizationMutation::CreateGroup {
            group_id: "receipt-test".into(), display_name: "Receipt test".into(), template: snapshot_fn(&[]),
        });
        let receipt = store.write(&delegate, &delegated_write, 140).expect("ordinary delegated write");
        assert_eq!(store.lookup_operation_receipt(&delegate, "delegated-receipt", 140).expect("own original operation"), Some(receipt.clone()));
        let second_device = "7".repeat(32);
        let second_session = "9".repeat(32);
        let delegated_person = format!("{:064x}", 3);
        client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Second device','desktop','allowed',140,$5)", &[&workspace, &ids[0], &second_device, &"6".repeat(64), &delegated_person]).expect("same member second device");
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) SELECT $1,workspace_id,server_id,member_id,person_id,$2,policy_generation,'active',140,140,idle_expires_at_unix_ms,expires_at_unix_ms FROM yichen_server.short_sessions WHERE workspace_id=$3 AND session_id=$4", &[&second_session, &second_device, &workspace, &format!("{:032x}", 203)]).expect("same member renewed session");
        let second_actor = ServerAuthorizationActor::SharedMember(SharedMemberContext::from_authenticated_session(workspace.clone(), second_session).expect("second context"));
        assert_eq!(store.lookup_operation_receipt(&second_actor, "delegated-receipt", 140).expect("member key across devices"), Some(receipt.clone()));
        assert_eq!(store.lookup_operation_receipt(&ServerAuthorizationActor::SharedMember(contexts[1].clone()), "delegated-receipt", 140), Err(ServerAuthorizationError::Denied), "without modify current authority denies even a known op id");
        assert_eq!(
            store.set_member_status(
                &delegate,
                &ids[0],
                4,
                ServerMemberStatus::Active,
                ServerMemberStatus::Suspended,
                "protected-status",
                "test",
                140
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            store.revoke_member_device(
                &delegate,
                &ids[0],
                &format!("{:032x}", 103),
                4,
                "protected-device",
                "test",
                140
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            store.write(
                &delegate,
                &template_write(&users, &[SERVER_AUTHORIZATION_MODIFY], "protected-template"),
                140
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            store.write(
                &delegate,
                &request(
                    "protected-self",
                    ServerAuthorizationMutation::EditMember {
                        member_id: ids[0].clone(),
                        expected_revision: 4,
                        snapshot: ServerAuthorizationSnapshot::default()
                    }
                ),
                140
            ),
            Err(ServerAuthorizationError::Denied)
        );
        let protected_preview = store
            .preview_overwrite(
                &delegate,
                SERVER_AUTHORIZATION_USER_GROUP,
                "protected-preview",
                140,
            )
            .expect("preview includes protected member");
        assert_eq!(
            store.write(
                &delegate,
                &request(
                    "protected-overwrite",
                    ServerAuthorizationMutation::CommitOverwrite {
                        preview_id: protected_preview.preview_id
                    }
                ),
                140
            ),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            store
                .load_member_authorization(&actor, &ids[1], 140)
                .expect("no partial success")
                .revision,
            2
        );
        let mut effect = client.transaction().expect("effect transaction");
        assert_eq!(
            store.assert_account_lifecycle_allowed(&mut effect, &delegate, &ids[0], 140),
            Err(ServerAuthorizationError::Denied)
        );
        effect.rollback().expect("rollback");
        let mut effect = client.transaction().expect("effect transaction");
        store
            .final_effect_fence(
                &mut effect,
                &contexts[0],
                4,
                SERVER_AUTHORIZATION_MODIFY,
                140,
            )
            .expect("current effect fence");
        let mut rival = databases.connect(&target).expect("rival");
        rival
            .batch_execute("SET lock_timeout='100ms'")
            .expect("bounded lock probe");
        assert!(rival.query_one("SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR UPDATE", &[&workspace]).is_err(), "state fence must exclude revocation until actual effect transaction ends");
        effect.rollback().expect("effect complete");
        rival.query_one("SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR UPDATE", &[&workspace]).expect("fence released after effect");
        store
            .write(
                &actor,
                &request(
                    "revoke",
                    ServerAuthorizationMutation::EditMember {
                        member_id: ids[0].clone(),
                        expected_revision: 4,
                        snapshot: ServerAuthorizationSnapshot::default(),
                    },
                ),
                150,
            )
            .expect("revoke");
        let before_denied: i64 = client.query_one("SELECT count(*) FROM yichen_server.authorization_operations", &[]).expect("operations before denied replay").get(0);
        assert_eq!(store.lookup_operation_receipt(&delegate, "delegated-receipt", 150), Err(ServerAuthorizationError::Denied), "revoked managers cannot read an old receipt");
        assert_eq!(store.lookup_operation_receipt(&second_actor, "delegated-receipt", 150), Err(ServerAuthorizationError::Denied), "revocation applies to every session of the same member");
        assert_eq!(store.write(&delegate, &delegated_write, 150), Err(ServerAuthorizationError::Denied), "the exact old body and operation cannot bypass current authority");
        assert_eq!(store.write(&second_actor, &delegated_write, 150), Err(ServerAuthorizationError::Denied), "a second device cannot bypass revocation by replay");
        assert_eq!(client.query_one("SELECT count(*) FROM yichen_server.authorization_operations", &[]).expect("operations after denied replay").get::<_, i64>(0), before_denied, "denied replay must not alter the operation ledger");
        let mut effect = client.transaction().expect("effect transaction");
        assert_eq!(
            store.final_effect_fence(
                &mut effect,
                &contexts[0],
                4,
                SERVER_AUTHORIZATION_MODIFY,
                150
            ),
            Err(ServerAuthorizationError::Conflict)
        );
        effect.rollback().expect("rollback");
        let scoped = store.with_shared_effect_if_active(
            &contexts[0],
            Some(SERVER_AUTHORIZATION_MODIFY),
            150,
            || Ok::<_, ()>("must not execute"),
        );
        assert!(matches!(
            scoped,
            Err(ServerAuthorizedEffectError::Authorization(
                ServerAuthorizationError::Denied
            ))
        ));
        store.write(&actor, &request("restore-delegate", ServerAuthorizationMutation::EditMember {
            member_id: ids[0].clone(), expected_revision: 5, snapshot: snapshot_fn(&[SERVER_AUTHORIZATION_MODIFY]),
        }), 150).expect("owner restores current management authority");
        {
            let session_id = format!("{:032x}", 203);
            let mut qualified_client = databases.connect(&target).expect("qualification connect");
            qualified_client.batch_execute("SET lock_timeout='100ms'").expect("bounded shared-lock regression");
            let readonly_sessions = PostgresSessionStore::new(qualified_client);
            let clock_and_revision = |client: &mut postgres::Client| {
                let row = client.query_one(
                    "SELECT s.last_seen_at_unix_ms,s.idle_expires_at_unix_ms,s.expires_at_unix_ms,s.state,s.policy_generation,c.revision
                     FROM yichen_server.short_sessions s JOIN yichen_server.authorization_current c
                       ON c.workspace_id=s.workspace_id AND c.member_id=s.member_id
                     WHERE s.workspace_id=$1 AND s.session_id=$2",
                    &[&workspace, &session_id],
                ).expect("qualification facts");
                (row.get::<_, i64>(0), row.get::<_, i64>(1), row.get::<_, i64>(2),
                    row.get::<_, String>(3), row.get::<_, i64>(4), row.get::<_, i64>(5))
            };
            let before = clock_and_revision(&mut client);
            let (qualified, qualified_at) = store.with_shared_effect_if_active(
                &contexts[0], Some(SERVER_AUTHORIZATION_MODIFY), 150,
                || readonly_sessions.qualify_current_session_readonly(&session_id),
            ).expect("current qualification must remain compatible with the original shared Use fence");
            assert!(qualified.member_id == ids[0] && qualified.workspace_id == workspace
                && qualified.session_id == session_id && qualified_at >= before.0 as u64);
            assert!(clock_and_revision(&mut client) == before,
                "read-only qualification must not renew the clock or change state, policy or authorization revision");

            client.execute("UPDATE yichen_server.short_sessions SET idle_expires_at_unix_ms=100 WHERE session_id=$1", &[&session_id]).expect("expired qualification fixture");
            let expired_before = clock_and_revision(&mut client);
            assert_eq!(readonly_sessions.qualify_current_session_readonly(&session_id)
                .err().expect("expired session must remain denied").kind(),
                ServerSessionErrorKind::SessionExpired);
            assert!(clock_and_revision(&mut client) == expired_before,
                "expiry rejection is not a session mutation or renewal");
            client.execute("UPDATE yichen_server.short_sessions SET idle_expires_at_unix_ms=$2,policy_generation=2 WHERE session_id=$1",
                &[&session_id, &before.1]).expect("current policy mismatch fixture");
            let policy_before = clock_and_revision(&mut client);
            assert_eq!(readonly_sessions.qualify_current_session_readonly(&session_id)
                .err().expect("stale policy must remain denied").kind(),
                ServerSessionErrorKind::MemberPolicyRejected);
            assert!(clock_and_revision(&mut client) == policy_before,
                "policy rejection must remain fail-closed without modifying the session");
            client.execute("UPDATE yichen_server.short_sessions SET policy_generation=$2 WHERE session_id=$1",
                &[&session_id, &before.4]).expect("restore original session policy");
            assert!(clock_and_revision(&mut client) == before);
        }
        let before_replay = client.query_one("SELECT (SELECT count(*) FROM yichen_server.authorization_operations),(SELECT count(*) FROM yichen_server.authorization_audit)", &[]).expect("counts before restored replay");
        assert_eq!(store.lookup_operation_receipt(&delegate, "delegated-receipt", 150).expect("restored receipt access"), Some(receipt.clone()));
        assert_eq!(store.write(&delegate, &delegated_write, 150).expect("restored same operation replay"), receipt);
        assert_eq!(store.write(&second_actor, &delegated_write, 150).expect("same member second-device replay after restored authority"), receipt);
        let after_replay = client.query_one("SELECT (SELECT count(*) FROM yichen_server.authorization_operations),(SELECT count(*) FROM yichen_server.authorization_audit)", &[]).expect("counts after restored replay");
        assert_eq!((before_replay.get::<_, i64>(0), before_replay.get::<_, i64>(1)), (after_replay.get::<_, i64>(0), after_replay.get::<_, i64>(1)), "restored replay returns only the original receipt without a new effect or audit operation");
        let before = store
            .load_member_authorization(&actor, &ids[1], 150)
            .expect("snapshot before lifecycle");
        let status = store
            .set_member_status(
                &actor,
                &ids[1],
                before.revision,
                ServerMemberStatus::Active,
                ServerMemberStatus::Suspended,
                "suspend",
                "test",
                150,
            )
            .expect("owner suspend");
        assert!(status.changed);
        assert_eq!(
            store
                .set_member_status(
                    &actor,
                    &ids[1],
                    before.revision,
                    ServerMemberStatus::Active,
                    ServerMemberStatus::Suspended,
                    "suspend",
                    "test",
                    151
                )
                .expect("durable status replay"),
            status
        );
        store
            .set_member_status(
                &actor,
                &ids[1],
                before.revision,
                ServerMemberStatus::Suspended,
                ServerMemberStatus::Active,
                "reactivate",
                "test",
                151,
            )
            .expect("reactivate without copying");
        assert_eq!(
            store
                .load_member_authorization(&actor, &ids[1], 151)
                .expect("unchanged personal snapshot"),
            before
        );
        let device = format!("{:032x}", 105);
        store
            .revoke_member_device(&actor, &ids[2], &device, 2, "revoke-device", "test", 151)
            .expect("finite device revoke");
        let state: String = client.query_one("SELECT state FROM yichen_server.short_sessions WHERE workspace_id=$1 AND member_id=$2", &[&workspace, &ids[2]]).expect("session state").get(0);
        assert_eq!(state, "revoked");
        let component = ServerPermissionDefinition {
            display_name: Some("File-root reconciliation fixture".into()),
            permission_id: "component:root_fixture:use".into(),
            definition_version: 1, security_epoch: 1,
            trusted_provider_id: "root_fixture.author".into(),
            security_definition_id: "root_fixture.v1".into(),
            published: true, adapter_available: true,
        };
        store.reconcile_registered_components(&owner, vec![component.clone()], 152).expect("owned component registration");
        {
            let mut in_flight = client.transaction().expect("member effect fence");
            in_flight.query_one(
                "SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR SHARE",
                &[&workspace],
            ).expect("original shared authorization fence");
            store.reconcile_registered_components(&owner, vec![component.clone()], 152)
                .expect("unchanged component catalog does not wait for another member effect");
            let fake_owner = TrustedLocalOwnerContext::from_trusted_host(
                workspace.clone(), "0".repeat(64), "1".repeat(32),
            ).expect("claimed owner fixture");
            assert_eq!(store.reconcile_registered_components(&fake_owner, vec![component.clone()], 152),
                Err(ServerAuthorizationError::Denied), "read fast path still checks the real owner");
            in_flight.rollback().expect("release original effect fence");
        }
        let file_root = ServerFileRootDefinition {
            root_id: "fixture-files".into(), security_generation: 1, definition_version: 1,
            published: true, directory_anchors: ["fixture-root-anchor".into()].into(),
        };
        store.reconcile_published_roots(&owner, vec![file_root.clone()], 152).expect("owned roots reconcile");
        let persisted: String = client.query_one("SELECT catalog_json FROM yichen_server.authorization_state WHERE workspace_id=$1", &[&workspace]).expect("actual current catalog").get(0);
        let persisted: serde_json::Value = serde_json::from_str(&persisted).expect("catalog JSON");
        assert_eq!(persisted["permissions"][&component.permission_id]["published"], true, "root publication must not tombstone components");
        assert_eq!(persisted["roots"][&file_root.root_id]["published"], true);
        let before_noop: i64 = client.query_one("SELECT count(*) FROM yichen_server.authorization_operations", &[]).expect("operation count before root no-op").get(0);
        store.reconcile_published_roots(&owner, vec![file_root], 153).expect("unchanged roots");
        let after_noop: i64 = client.query_one("SELECT count(*) FROM yichen_server.authorization_operations", &[]).expect("operation count after root no-op").get(0);
        assert_eq!(before_noop, after_noop, "unchanged roots do not create redundant audit operations");
        let mut updated_component = component.clone();
        updated_component.display_name = Some("Updated component, unchanged file roots".into());
        store.reconcile_registered_components(&owner, vec![updated_component], 153).expect("component-only reconcile after roots");
        let persisted: String = client.query_one("SELECT catalog_json FROM yichen_server.authorization_state WHERE workspace_id=$1", &[&workspace]).expect("catalog after component reconcile").get(0);
        let persisted: serde_json::Value = serde_json::from_str(&persisted).expect("catalog JSON");
        assert_eq!(persisted["roots"]["fixture-files"]["published"], true, "component registration must retain current file roots");
        assert_eq!(persisted["roots"]["fixture-files"]["security_generation"], 1);
        let fake_owner = TrustedLocalOwnerContext::from_trusted_host(workspace.clone(), "0".repeat(64), "1".repeat(32)).expect("untrusted claimed owner fixture");
        assert_eq!(store.reconcile_published_roots(&fake_owner, vec![], 153), Err(ServerAuthorizationError::Denied));
        let mut root_fence = client.transaction().expect("owner-only root change lease");
        store.published_roots_change_fence(&mut root_fence, &owner, 153).expect("actual owner exclusive catalog fence");
        assert!(rival.query_one("SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR KEY SHARE", &[&workspace]).is_err(), "exclusive root publication fence excludes shared file authorization");
        root_fence.rollback().expect("actual root change lease completion");
        rival.query_one("SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR KEY SHARE", &[&workspace]).expect("root change fence releases on actual completion");
        let counts = client.query_one("SELECT (SELECT count(*) FROM yichen_server.authorization_operations),(SELECT count(*) FROM yichen_server.authorization_audit)", &[]).expect("audit counts");
        assert_eq!(counts.get::<_, i64>(0), counts.get::<_, i64>(1));
        assert!(
            client
                .execute(
                    "UPDATE yichen_server.authorization_snapshots SET snapshot_json='{}'",
                    &[]
                )
                .is_err(),
            "snapshot history is immutable"
        );
    }));
    let stopped = manager.stop(StopReason::UserRequest);
    assert!(stopped.is_ok(), "isolated runtime must stop");
    // Preserve isolated evidence on failure; never remove a computed unchecked root.
    if outcome.is_err() {
        std::panic::resume_unwind(outcome.err().expect("failure"));
    }
}

fn snapshot_fn(ids: &[&str]) -> ServerAuthorizationSnapshot {
    snapshot(ids)
}
