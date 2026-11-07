//! Original Server records in a new owned cluster; no App or wire authority.
use std::{fs, path::PathBuf};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PostgresMembershipStore, PostgresServerStore, ServerOwnerRecord, ServerWorkspaceRecord,
    ServerWorkspaceState, server_migration_set,
};

fn snapshot(client: &mut postgres::Client) -> String {
    client.query_one("SELECT jsonb_build_object(
        'members',(SELECT jsonb_agg(to_jsonb(m) ORDER BY member_id) FROM yichen_server.members m),
        'devices',(SELECT jsonb_agg(to_jsonb(d) ORDER BY member_id,device_id) FROM yichen_server.member_devices d),
        'sessions',(SELECT jsonb_agg(to_jsonb(s) ORDER BY session_id) FROM yichen_server.short_sessions s))::text", &[]).unwrap().get(0)
}

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime"]
fn canonical_creator_projection_is_read_only_exact_and_keeps_legacy_member32() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let nonce = yichen_identity::IdentityCrypto::new()
        .random_identifier::<16>()
        .unwrap()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.validation/pdi-20261017/owner-pg-fixtures");
    fs::create_dir_all(&base).unwrap();
    let base = base.canonicalize().unwrap();
    let root = base.join(nonce);
    fs::create_dir(&root).unwrap();
    assert!(root.canonicalize().unwrap().starts_with(&base));
    let credential = BootstrapCredential::from_secret("f".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager =
        PostgresProcessManager::new(&runtime, root.join("cluster"), credential).unwrap();
    manager.start().unwrap();
    eprintln!("retained isolated owner projection: {}", root.display());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let databases = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("a".repeat(32)).unwrap();
        databases.ensure_workspace_database(&key).unwrap();
        let target = DatabaseTarget::workspace(&key);
        databases
            .apply_migrations(&target, &server_migration_set().unwrap())
            .unwrap();
        let owner = ServerOwnerRecord {
            workspace_id: key.as_str().to_owned(),
            person_id: "d".repeat(64),
            identity_public_key: "e".repeat(64),
            device_id: "f".repeat(32),
            device_public_key: "c".repeat(64),
            bound_at_unix_ms: 1,
        };
        let store = PostgresServerStore::new(databases.connect(&target).unwrap());
        store
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: owner.workspace_id.clone(),
                    server_id: "b".repeat(32),
                    display_name: "Synthetic owner projection".into(),
                    server_public_key: "c".repeat(64),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: 1,
                    activated_at_unix_ms: None,
                },
                &owner,
            )
            .unwrap();
        store.activate(&owner.workspace_id, 2).unwrap();
        let writer = PostgresMembershipStore::new(store.into_client().unwrap());
        let mut read_client = databases.connect(&target).unwrap();
        read_client
            .batch_execute("SET default_transaction_read_only=on")
            .unwrap();
        let reader = PostgresMembershipStore::new(read_client);
        let mut diagnostic = databases.connect(&target).unwrap();
        let prepared = reader.read_owner_principal(&owner).unwrap().unwrap();
        assert_eq!(
            prepared.member_id, owner.workspace_id,
            "original prepare already issues the owner member"
        );
        diagnostic
            .execute(
                "DELETE FROM yichen_server.members WHERE member_id=$1",
                &[&prepared.member_id],
            )
            .unwrap();
        let before = snapshot(&mut diagnostic);
        assert!(reader.read_owner_principal(&owner).unwrap().is_none());
        assert_eq!(
            snapshot(&mut diagnostic),
            before,
            "missing projection must not materialize owner"
        );
        let created = writer
            .ensure_owner_principal(&owner.workspace_id, 3)
            .unwrap();
        assert_eq!(
            reader.read_owner_principal(&owner).unwrap().unwrap(),
            created
        );

        let extra_device = "8".repeat(32);
        diagnostic
            .execute(
                "INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,
            device_public_key,device_name,device_type,status,added_at_unix_ms)
            VALUES($1,$2,$3,$4,'Synthetic extra','desktop','allowed',4)",
                &[
                    &owner.workspace_id,
                    &created.member_id,
                    &extra_device,
                    &"9".repeat(64),
                ],
            )
            .unwrap();
        let before = snapshot(&mut diagnostic);
        assert!(reader.read_owner_principal(&owner).unwrap().is_none());
        assert_eq!(
            snapshot(&mut diagnostic),
            before,
            "display query must not revoke extra device or advance policy"
        );
        writer
            .ensure_owner_principal(&owner.workspace_id, 5)
            .unwrap();
        assert!(reader.read_owner_principal(&owner).unwrap().is_some());

        // Existing ensure_owner_principal is the only canonicalizing writer.
        diagnostic
            .execute(
                "DELETE FROM yichen_server.members WHERE member_id=$1",
                &[&created.member_id],
            )
            .unwrap();
        let legacy = "4".repeat(32);
        diagnostic.execute(r#"INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,
            display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id)
            VALUES($1,$2,$3,$4,'Synthetic legacy creator','member','active','["all_members","member"]',1,6,6,'member')"#,
            &[&legacy,&owner.workspace_id,&"b".repeat(32),&owner.person_id]).unwrap();
        assert!(reader.read_owner_principal(&owner).unwrap().is_none());
        let canonical = writer
            .ensure_owner_principal(&owner.workspace_id, 7)
            .unwrap();
        assert_eq!(canonical.member_id, legacy);
        assert_ne!(canonical.member_id, owner.workspace_id);
        assert_eq!(
            reader.read_owner_principal(&owner).unwrap().unwrap(),
            canonical
        );

        for field in [
            "person",
            "identity_key",
            "device",
            "device_key",
            "workspace",
        ] {
            let mut wrong = owner.clone();
            match field {
                "person" => wrong.person_id = "9".repeat(64),
                "identity_key" => wrong.identity_public_key = "9".repeat(64),
                "device" => wrong.device_id = "9".repeat(32),
                "device_key" => wrong.device_public_key = "9".repeat(64),
                "workspace" => wrong.workspace_id = "9".repeat(32),
                _ => unreachable!(),
            }
            assert!(
                reader.read_owner_principal(&wrong).unwrap().is_none(),
                "owner mismatch: {field}"
            );
        }
        for (role, status, primary) in [
            ("member", "active", "core_administrator"),
            ("owner", "suspended", "core_administrator"),
            ("owner", "active", "administrator"),
        ] {
            diagnostic.execute("UPDATE yichen_server.members SET role=$2,status=$3,primary_role_id=$4 WHERE member_id=$1",
                &[&legacy,&role,&status,&primary]).unwrap();
            let before = snapshot(&mut diagnostic);
            assert!(reader.read_owner_principal(&owner).unwrap().is_none());
            assert_eq!(snapshot(&mut diagnostic), before);
        }
        diagnostic.execute("UPDATE yichen_server.members SET role='owner',status='active',primary_role_id='core_administrator' WHERE member_id=$1", &[&legacy]).unwrap();
        diagnostic.execute("UPDATE yichen_server.member_devices SET device_public_key=$3 WHERE member_id=$1 AND device_id=$2",
            &[&legacy,&owner.device_id,&"9".repeat(64)]).unwrap();
        assert!(reader.read_owner_principal(&owner).unwrap().is_none());
        let before = snapshot(&mut diagnostic);
        assert!(reader.read_owner_principal(&owner).unwrap().is_none());
        assert_eq!(snapshot(&mut diagnostic), before);
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    if let Err(primary) = outcome {
        std::panic::resume_unwind(primary);
    }
    stopped.expect("explicit owned PG shutdown");
}
