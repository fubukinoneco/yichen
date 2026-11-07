use std::{fs, path::PathBuf};
use yichen_contracts::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::*;

#[test]
#[ignore = "requires isolated prepared PostgreSQL and synthetic member/device evidence"]
fn short_acceptance_holds_current_device_key_and_download_permission() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let approved = workspace_root.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).unwrap();
    let nonce = yichen_identity::IdentityCrypto::new()
        .random_identifier::<16>()
        .unwrap();
    let nonce: String = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
    let fixture = approved.join(format!("acceptance-device-fence-{nonce}"));
    fs::create_dir(&fixture).unwrap();
    assert_eq!(
        fixture.canonicalize().unwrap().parent(),
        Some(approved.canonicalize().unwrap().as_path())
    );
    println!(
        "A1 short acceptance fixture retained: {}",
        fixture.display()
    );
    let cluster = fixture.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut process = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    process.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = process.database_catalog().unwrap();
        let workspace = "a".repeat(32);
        let key = WorkspaceDatabaseKey::new(nonce.clone()).unwrap();
        let db = DatabaseTarget::workspace(&key);
        catalog.ensure_workspace_database(&key).unwrap();
        catalog
            .apply_migrations(&db, &server_migration_set().unwrap())
            .unwrap();
        let server = "b".repeat(32);
        let person = "e".repeat(64);
        let owner_device = "1".repeat(32);
        let workspace_store = PostgresServerStore::new(catalog.connect(&db).unwrap());
        workspace_store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server.clone(),
                    display_name: "Synthetic".into(),
                    server_public_key: "c".repeat(64),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: person.clone(),
                    identity_public_key: "f".repeat(64),
                    device_id: owner_device.clone(),
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: 1,
                },
            )
            .unwrap();
        workspace_store.activate(&workspace, 2).unwrap();
        let mut seed = workspace_store.into_client().unwrap();
        let member = "3".repeat(32);
        let actor_person = "4".repeat(64);
        let device = "5".repeat(32);
        let session = "8".repeat(32);
        let old_key = "6".repeat(64);
        let new_key = "7".repeat(64);
        seed.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Member','member','active','[\"all_members\"]',1,10,10,'member')",
            &[&member, &workspace, &server, &actor_person]).unwrap();
        seed.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Device','desktop','allowed',10,$5)",
            &[&workspace, &member, &device, &old_key, &actor_person]).unwrap();
        seed.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,1,'active',10,10,9223372036854775807,9223372036854775807)",
            &[&session, &workspace, &server, &member, &actor_person, &device]).unwrap();
        seed.batch_execute(
            "CREATE TABLE acceptance_marker(id integer PRIMARY KEY); SET lock_timeout='30ms'",
        )
        .unwrap();
        let store = PostgresServerAuthorizationStore::new(
            catalog.connect(&db).unwrap(),
            ServerAuthorizationCatalog::new(vec![], vec![]).unwrap(),
        );
        let owner =
            TrustedLocalOwnerContext::from_trusted_host(workspace.clone(), person, owner_device)
                .unwrap();
        let owner_actor = ServerAuthorizationActor::LocalOwner(owner.clone());
        store.initialize(&owner, "initialize", "test", 100).unwrap();
        store.write(&owner_actor, &ServerAuthorizationWriteRequest {
            operation_id: "join-fixture".into(), trace_id: "test".into(),
            mutation: ServerAuthorizationMutation::JoinMember {
                member_id: member.clone(), group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                expected_template_revision: 1,
            },
        }, 100).unwrap();
        store
            .reconcile_published_roots(
                &owner,
                vec![ServerFileRootDefinition {
                    root_id: "synthetic-root".into(),
                    security_generation: 1,
                    definition_version: 1,
                    published: true,
                    directory_anchors: ["root-anchor".into()].into(),
                }],
                101,
            )
            .unwrap();
        let revision = store
            .load_member_authorization(&owner_actor, &member, 102)
            .unwrap()
            .revision;
        store
            .write(
                &owner_actor,
                &ServerAuthorizationWriteRequest {
                    operation_id: "grant-download".into(),
                    trace_id: "test".into(),
                    mutation: ServerAuthorizationMutation::EditMember {
                        member_id: member.clone(),
                        expected_revision: revision,
                        snapshot: ServerAuthorizationSnapshot {
                            schema_version: 1,
                            grants: vec![],
                            file_rules: vec![ServerFileAuthorizationRule {
                                rule_id: "download-root".into(),
                                root_id: "synthetic-root".into(),
                                root_security_generation: 1,
                                directory_anchor: "root-anchor".into(),
                                include_descendants: true,
                                definition_version: 1,
                                allow: vec![ServerFileAction::Download],
                                deny: vec![],
                            }],
                        },
                    },
                },
                103,
            )
            .unwrap();
        let current = store.load_member_authorization(&owner_actor, &member, 104).unwrap();
        let plan = store.migration_dry_run(&owner, vec![ServerAuthorizationMigrationMapping {
            member_id: member.clone(), group_id: current.group_id, snapshot: current.snapshot,
        }], 104).unwrap();
        store.activate_migration(&owner, &plan, "activate-fixture", "test", 104).unwrap();
        let revision = store.load_member_authorization(&owner_actor, &member, 104).unwrap().revision;
        let context =
            SharedMemberContext::from_authenticated_session(workspace.clone(), session.clone())
                .unwrap();
        let target = ServerFileAuthorizationTarget {
            root_id: "synthetic-root".into(),
            root_security_generation: 1,
            definition_version: 1,
            directory_anchor: "root-anchor".into(),
            ancestor_anchors: [].into(),
        };
        let mut calls = 0;
        store.with_file_download_acceptance(&context, &member, &device, &target, revision, &old_key, 105, || {
            calls += 1;
            let blocked = seed.execute("UPDATE yichen_server.member_devices SET device_public_key=$4 WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",
                &[&workspace, &member, &device, &new_key]).expect_err("actual other connection cannot replace current key during fence");
            assert_eq!(blocked.code().map(|code| code.code()), Some("55P03"));
            seed.execute("INSERT INTO acceptance_marker VALUES(1)", &[]).unwrap();
            Ok::<(), ()>(())
        }).unwrap();
        assert_eq!(calls, 1);
        seed.execute("UPDATE yichen_server.member_devices SET device_public_key=$4 WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",
            &[&workspace, &member, &device, &new_key]).unwrap();
        let result = store.with_file_download_acceptance(
            &context,
            &member,
            &device,
            &target,
            revision,
            &old_key,
            106,
            || {
                calls += 1;
                Ok::<(), ()>(())
            },
        );
        assert!(matches!(
            result,
            Err(ServerAuthorizedEffectError::Authorization(
                ServerAuthorizationError::Denied
            ))
        ));
        store
            .with_shared_device_effect_if_active(
                &context,
                None,
                &member,
                &device,
                &new_key,
                107,
                || Ok::<(), ()>(()),
            )
            .unwrap();
        let result = store.with_shared_device_effect_if_active(
            &context,
            None,
            &member,
            &device,
            &old_key,
            108,
            || {
                calls += 1;
                Ok::<(), ()>(())
            },
        );
        assert!(matches!(
            result,
            Err(ServerAuthorizedEffectError::Authorization(
                ServerAuthorizationError::Denied
            ))
        ));
        store
            .write(
                &owner_actor,
                &ServerAuthorizationWriteRequest {
                    operation_id: "revoke-download".into(),
                    trace_id: "test".into(),
                    mutation: ServerAuthorizationMutation::EditMember {
                        member_id: member.clone(),
                        expected_revision: revision,
                        snapshot: ServerAuthorizationSnapshot::default(),
                    },
                },
                109,
            )
            .unwrap();
        let revision = store
            .load_member_authorization(&owner_actor, &member, 110)
            .unwrap()
            .revision;
        let result = store.with_file_download_acceptance(
            &context,
            &member,
            &device,
            &target,
            revision,
            &new_key,
            111,
            || {
                calls += 1;
                Ok::<(), ()>(())
            },
        );
        assert!(matches!(
            result,
            Err(ServerAuthorizedEffectError::Authorization(
                ServerAuthorizationError::Denied
            ))
        ));
        assert_eq!(
            calls, 1,
            "replaced device key or revoked Download never enters callback"
        );
        seed.execute(
            "UPDATE yichen_server.short_sessions SET state='revoked' WHERE session_id=$1",
            &[&session],
        )
        .unwrap();
        let result = store.with_shared_device_effect_if_active(
            &context,
            None,
            &member,
            &device,
            &new_key,
            112,
            || Ok::<(), ()>(()),
        );
        assert!(matches!(
            result,
            Err(ServerAuthorizedEffectError::Authorization(
                ServerAuthorizationError::Denied
            ))
        ));
    }));
    process
        .stop(StopReason::UserRequest)
        .expect("stop only own acceptance fixture");
    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
