//! Read-only device loss facts in an owned PG cluster; no App, transport,
//! provider, or remote account authentication is claimed by this gate.
use std::{fs, path::PathBuf};
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_server::{PostgresMembershipStore, PostgresServerStore, PostgresSessionStore,
    ServerDeviceConnectionKey, ServerDeviceConnectionState, ServerOwnerRecord, ServerSessionErrorKind,
    ServerWorkspaceRecord, ServerWorkspaceState, WORKSPACE_DISCONNECT_GRACE_MS, server_migration_set};

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime"]
fn exact_device_connection_facts_are_read_only_and_new_session_does_not_lose_other_device_identity() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let database = WorkspaceDatabaseKey::new("a".repeat(32)).expect("preflight DB key");
    let workspace = database.as_str().to_owned();
    let person = "e".repeat(64);
    let device = "1".repeat(32);
    let nonce = yichen_identity::IdentityCrypto::new().random_identifier::<16>().unwrap()
        .iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.validation/device-connection-20261008");
    fs::create_dir_all(&base).unwrap();
    let base = base.canonicalize().unwrap();
    let root = base.join(nonce);
    fs::create_dir(&root).unwrap();
    assert!(root.canonicalize().unwrap().starts_with(&base));
    let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, root.join("cluster")).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential).unwrap();
    manager.start().unwrap();
    eprintln!("retained isolated device facts: {}", root.display());
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let databases = manager.database_catalog().unwrap();
        databases.ensure_workspace_database(&database).unwrap();
        let target = DatabaseTarget::workspace(&database);
        databases.apply_migrations(&target, &server_migration_set().unwrap()).unwrap();
        let owner = PostgresServerStore::new(databases.connect(&target).unwrap());
        owner.prepare(&ServerWorkspaceRecord {
            workspace_id: workspace.clone(), server_id: "b".repeat(32), display_name: "Device facts".into(),
            server_public_key: "c".repeat(64), tls_certificate_sha256: "d".repeat(64), license_expires_at_unix_ms: None,
            state: ServerWorkspaceState::Provisioning, created_at_unix_ms: 1, activated_at_unix_ms: None,
        }, &ServerOwnerRecord {
            workspace_id: workspace.clone(), person_id: person.clone(), identity_public_key: "f".repeat(64),
            device_id: device.clone(), device_public_key: "2".repeat(64), bound_at_unix_ms: 1,
        }).unwrap();
        owner.activate(&workspace, 2).unwrap();
        PostgresMembershipStore::new(owner.into_client().unwrap()).ensure_owner_principal(&workspace, 2).unwrap();
        let sessions = PostgresSessionStore::new(databases.connect(&target).unwrap());
        let created = 10_000;
        let original = sessions.establish_owner_local(&workspace, &person, &device, created).unwrap();
        sessions.record_successful_interaction(&original.session_id, created).unwrap();
        let key = ServerDeviceConnectionKey { workspace_id: workspace.clone(), member_id: original.member_id.clone(), device_id: device.clone() };
        let boundary = created + WORKSPACE_DISCONNECT_GRACE_MS;
        let mut diagnostic = databases.connect(&target).unwrap();
        let snapshot = |client: &mut postgres::Client| -> String {
            client.query_one("SELECT jsonb_build_object('sessions',(SELECT jsonb_agg(to_jsonb(s) ORDER BY session_id) FROM yichen_server.short_sessions s),'interaction',(SELECT jsonb_agg(to_jsonb(i) ORDER BY member_id,device_id) FROM yichen_server.member_device_interactions i))::text", &[]).unwrap().get(0)
        };
        let before = snapshot(&mut diagnostic);
        assert_eq!(sessions.device_connection_states(&[key.clone(), key.clone()], boundary).unwrap()[&key], ServerDeviceConnectionState::Connected);
        assert_eq!(sessions.device_connection_states(&[key.clone()], boundary + 1).unwrap()[&key],
            ServerDeviceConnectionState::Disconnected { since_unix_ms: boundary });
        assert_eq!(snapshot(&mut diagnostic), before, "observing loss neither refreshes nor changes any session/interaction");
        let other_device = "3".repeat(32);
        diagnostic.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Other synthetic device','desktop','allowed',10,$5)",
            &[&workspace,&original.member_id,&other_device,&"4".repeat(64),&person]).unwrap();
        diagnostic.execute("INSERT INTO yichen_server.member_device_interactions(workspace_id,member_id,device_id,last_successful_interaction_at_unix_ms) VALUES($1,$2,$3,$4)",
            &[&workspace,&original.member_id,&other_device,&((boundary + 1) as i64)]).unwrap();
        assert_eq!(sessions.device_connection_states(&[key.clone()], boundary + 1).unwrap()[&key],
            ServerDeviceConnectionState::Disconnected { since_unix_ms: boundary }, "another device cannot replace the interrupted device");
        let missing = ServerDeviceConnectionKey { device_id: "5".repeat(32), ..key.clone() };
        assert_eq!(sessions.device_connection_states(&[missing], boundary).err().unwrap().kind(), ServerSessionErrorKind::Unavailable);
        let next = sessions.establish_owner_local(&workspace, &person, &device, boundary + 2).unwrap();
        assert_ne!(next.session_id, original.session_id);
        assert_eq!(sessions.device_connection_states(&[key.clone()], boundary + 3).unwrap()[&key], ServerDeviceConnectionState::Connected);
        diagnostic.execute("UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=$4 WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3",
            &[&workspace,&original.member_id,&device,&((boundary + 4) as i64)]).unwrap();
        assert_eq!(sessions.device_connection_states(&[key.clone()], boundary + 4).unwrap()[&key], ServerDeviceConnectionState::Ineligible);
        assert!(sessions.device_connection_states(&[], boundary).unwrap().is_empty());
    }));
    let stopped = manager.stop(StopReason::ApplicationShutdown);
    if let Err(primary) = outcome { std::panic::resume_unwind(primary); }
    stopped.expect("explicit owned PG shutdown");
}
