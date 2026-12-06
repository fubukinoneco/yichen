//! Exact legacy/A1 compatibility boundary; no AppHandle, network or provider.
use std::{fs, path::PathBuf};

use yichen_contracts::{
    SERVER_AUTHORIZATION_USER_GROUP, ServerAuthorizationMigrationMapping,
    ServerAuthorizationSnapshot, ServerMemberStatus,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PostgresMembershipStore, PostgresServerAuthorizationStore, PostgresServerStore,
    ServerAuthorizationActor, ServerAuthorizationCatalog, ServerMemberDeviceStatus,
    ServerMembershipErrorKind, ServerOwnerRecord, ServerWorkspaceRecord, ServerWorkspaceState,
    TrustedLocalOwnerContext, server_migration_set,
};

const STATE_SNAPSHOT_SQL: &str = "SELECT jsonb_build_object('members',(SELECT jsonb_agg(to_jsonb(m) ORDER BY member_id) FROM yichen_server.members m),'devices',(SELECT jsonb_agg(to_jsonb(d) ORDER BY member_id,device_id) FROM yichen_server.member_devices d),'policy',(SELECT jsonb_agg(to_jsonb(p)) FROM yichen_server.policy_state p),'authorization',(SELECT jsonb_agg(to_jsonb(a)) FROM yichen_server.authorization_state a),'operations',(SELECT count(*) FROM yichen_server.authorization_operations))::text";

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime"]
fn legacy_member_mutations_preserve_inactive_behavior_and_classify_active_a1_guard() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let workspace = "a".repeat(32);
    let server = "b".repeat(32);
    let owner_person = "e".repeat(64);
    let owner_device = "1".repeat(32);
    let member = "3".repeat(32);
    let person = "4".repeat(64);
    let device = "5".repeat(32);
    let key = WorkspaceDatabaseKey::new(workspace.clone()).expect("database key preflight");
    let owner = TrustedLocalOwnerContext::from_trusted_host(
        workspace.clone(),
        owner_person.clone(),
        owner_device.clone(),
    )
    .expect("local owner preflight");
    let nonce = yichen_identity::IdentityCrypto::new()
        .random_identifier::<16>()
        .expect("nonce")
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.validation/server-legacy-management-20261008");
    fs::create_dir_all(&base).expect("validation base");
    let base = base.canonicalize().expect("validation base canonical");
    let root = base.join(nonce);
    fs::create_dir(&root).expect("fresh owned root");
    let root = root.canonicalize().expect("owned root canonical");
    assert!(root.starts_with(&base) && root != base);
    println!("Legacy membership fixture retained: {}", root.display());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start owned cluster");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let databases = manager.database_catalog().expect("database catalog");
        databases
            .ensure_workspace_database(&key)
            .expect("workspace database");
        let target = DatabaseTarget::workspace(&key);
        databases
            .apply_migrations(&target, &server_migration_set().expect("migrations"))
            .expect("server schema");
        let workspace_store =
            PostgresServerStore::new(databases.connect(&target).expect("connect"));
        workspace_store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server.clone(),
                    display_name: "Legacy management fixture".into(),
                    server_public_key: "c".repeat(64),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: owner_person,
                    identity_public_key: "f".repeat(64),
                    device_id: owner_device,
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: 1,
                },
            )
            .expect("prepare native owner");
        workspace_store
            .activate(&workspace, 2)
            .expect("activate workspace");
        let mut client = workspace_store.into_client().expect("observer client");
        client.execute(
            "INSERT INTO yichen_server.members (member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Synthetic member','member','active','[\"all_members\",\"member\"]',1,10,10,'member')",
            &[&member, &workspace, &server, &person],
        ).expect("synthetic legacy member");
        client.execute(
            "INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Synthetic device','desktop','allowed',10,$5)",
            &[&workspace, &member, &device, &"6".repeat(64), &person],
        ).expect("synthetic allowed device");
        let membership =
            PostgresMembershipStore::new(databases.connect(&target).expect("membership"));
        client.execute("UPDATE yichen_server.members SET account_managed=true WHERE member_id=$1",
            &[&member]).expect("account-managed fixture");
        client.execute(
            "INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Second device','desktop','allowed',10,$5)",
            &[&workspace, &member, &"7".repeat(32), &"8".repeat(64), &person],
        ).expect("second account device");
        let before_leave: String = client.query_one(STATE_SNAPSHOT_SQL, &[]).unwrap().get(0);
        assert_eq!(membership.leave_member(&workspace, &member, &person, 20).unwrap_err().kind(),
            ServerMembershipErrorKind::StateConflict);
        let after_leave: String = client.query_one(STATE_SNAPSHOT_SQL, &[]).unwrap().get(0);
        assert_eq!(before_leave, after_leave, "legacy leave cannot revoke either account device or its membership");
        client.execute("UPDATE yichen_server.members SET account_managed=false WHERE member_id=$1",
            &[&member]).expect("restore legacy fixture for existing compatibility tests");
        assert_eq!(
            membership
                .set_member_status(&workspace, &member, ServerMemberStatus::Suspended, 20)
                .expect("inactive suspension remains supported")
                .status,
            ServerMemberStatus::Suspended
        );
        membership
            .set_member_status(&workspace, &member, ServerMemberStatus::Active, 21)
            .expect("inactive reactivation remains supported");
        assert_eq!(
            membership
                .set_member_role(&workspace, &member, "administrator", 22)
                .expect("inactive legacy role remains supported")
                .primary_role_id,
            "administrator"
        );
        assert_eq!(
            membership
                .revoke_member_device(&workspace, &member, &device, 23)
                .expect("inactive device revocation remains supported")
                .status,
            ServerMemberDeviceStatus::Revoked
        );
        assert_eq!(
            membership
                .set_member_status(&workspace, &member, ServerMemberStatus::Suspended, 1)
                .expect_err("inactive anti-backward guard")
                .kind(),
            ServerMembershipErrorKind::StateConflict
        );

        let authorization = PostgresServerAuthorizationStore::new(
            databases.connect(&target).expect("authorization"),
            ServerAuthorizationCatalog::new(vec![], vec![]).expect("catalog"),
        );
        authorization
            .initialize(&owner, "initialize", "legacy.fixture", 30)
            .expect("normal A1 initialization");
        let plan = authorization
            .migration_dry_run(
                &owner,
                vec![ServerAuthorizationMigrationMapping {
                    member_id: member.clone(),
                    group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                    snapshot: ServerAuthorizationSnapshot {
                        schema_version: 1,
                        grants: vec![],
                        file_rules: vec![],
                    },
                }],
                31,
            )
            .expect("normal explicit migration plan");
        authorization
            .activate_migration(&owner, &plan, "activate", "legacy.fixture", 32)
            .expect("normal explicit A1 activation");
        let actor = ServerAuthorizationActor::LocalOwner(owner);
        assert!(
            authorization
                .management_snapshot(&actor, 33)
                .expect("active snapshot")
                .active
        );
        let before: String = client
            .query_one(STATE_SNAPSHOT_SQL, &[])
            .expect("pre-rejection state")
            .get(0);
        for result in [
            membership
                .set_member_status(&workspace, &member, ServerMemberStatus::Suspended, 34)
                .err(),
            membership
                .set_member_role(&workspace, &member, "member", 34)
                .err(),
            membership
                .revoke_member_device(&workspace, &member, &device, 34)
                .err(),
        ] {
            assert_eq!(
                result.expect("active legacy mutation rejected").kind(),
                ServerMembershipErrorKind::AuthorizationManagementRequired
            );
        }
        let after: String = client
            .query_one(STATE_SNAPSHOT_SQL, &[])
            .expect("post-rejection state")
            .get(0);
        assert_eq!(
            before, after,
            "active guard has no membership, policy or A1 effect"
        );
    }));
    let stopped = manager.stop(StopReason::UserRequest);
    if let Err(payload) = outcome {
        if stopped.is_err() {
            eprintln!("owned fixture PG shutdown failed after main failure");
        }
        std::panic::resume_unwind(payload);
    }
    stopped.expect("stop only the owned cluster");
    assert!(
        !cluster.join("postmaster.pid").exists(),
        "owned PostgreSQL actually exited"
    );
}
