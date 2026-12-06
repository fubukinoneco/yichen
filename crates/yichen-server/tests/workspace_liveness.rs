use std::{fs, path::PathBuf, sync::mpsc, thread, time::Duration};

use yichen_contracts::{ServerPixelRoomPresenceListRequest, ServerPixelRoomSessionRequest};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PixelRoomPublishedWorld, PostgresMembershipStore, PostgresPixelRoomStore, PostgresServerStore,
    PostgresSessionStore, ServerOwnerRecord, ServerPixelRoomErrorKind, ServerWorkspaceRecord,
    ServerWorkspaceState, WORKSPACE_DISCONNECT_GRACE_MS, server_migration_set,
    workspace_connected_member_ids,
};

fn native_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("native clock")
        .as_millis() as u64
}

fn publication(person: &str) -> PixelRoomPublishedWorld {
    let mut world: serde_json::Value = serde_json::from_str(include_str!(
        "../../../apps/yichen-desktop-ui/src/modules/pixel-room/world-template.json"
    ))
    .expect("owner source template");
    world["ownerId"] = serde_json::json!(person);
    PixelRoomPublishedWorld::new(person, &"9".repeat(32), 0, world.to_string())
        .expect("owner-native source")
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn workspace_liveness_snapshot_accepts_concurrent_ack_without_relaxing_qualification() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let temp = std::env::temp_dir()
        .canonicalize()
        .expect("temporary directory");
    let root = temp.join(format!(
        "yichen-workspace-liveness-{}-{}",
        std::process::id(),
        native_now()
    ));
    fs::create_dir(&root).expect("fresh isolated root");
    let root = root.canonicalize().expect("owned root");
    assert_eq!(root.parent(), Some(temp.as_path()));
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
        let database = WorkspaceDatabaseKey::new(workspace.clone()).expect("database key");
        let target = DatabaseTarget::workspace(&database);
        catalog
            .ensure_workspace_database(&database)
            .expect("database");
        catalog
            .apply_migrations(&target, &server_migration_set().expect("migrations"))
            .expect("actual server schema");
        let person = "e".repeat(64);
        let device = "1".repeat(32);
        let prepared_at = native_now();
        let server = PostgresServerStore::new(catalog.connect(&target).expect("server client"));
        server
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: "b".repeat(32),
                    display_name: "Liveness regression".into(),
                    server_public_key: "c".repeat(64),
                    tls_certificate_sha256: "d".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: prepared_at,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: person.clone(),
                    identity_public_key: "f".repeat(64),
                    device_id: device.clone(),
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: prepared_at,
                },
            )
            .expect("prepare");
        server.activate(&workspace, native_now()).expect("activate");
        PostgresMembershipStore::new(server.into_client().expect("membership client"))
            .ensure_owner_principal(&workspace, native_now())
            .expect("actual owner qualification");
        let sessions = PostgresSessionStore::new(catalog.connect(&target).expect("session client"));
        let session = sessions
            .establish_owner_local(&workspace, &person, &device, native_now())
            .expect("authenticated owner session");
        let scope = ServerPixelRoomSessionRequest {
            workspace_id: workspace.clone(),
            session_id: session.session_id.clone(),
            member_id: session.member_id.clone(),
            session_policy_generation: session.policy_generation,
        };
        let request_now = native_now();
        let (sent, completed) = mpsc::channel();
        let ack_session = session.session_id.clone();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            let ack_now = native_now();
            let result = sessions.record_successful_interaction(&ack_session, ack_now);
            let _ = sent.send((result, ack_now));
        });
        let (ack, ack_now) = completed
            .recv_timeout(Duration::from_secs(5))
            .expect("bounded concurrent authenticated ACK");
        ack.expect("session-derived interaction write");
        writer.join().expect("completed ACK writer");
        assert!(ack_now > request_now);

        let controlled =
            PostgresPixelRoomStore::new(catalog.connect(&target).expect("legacy reader"));
        assert_eq!(
            controlled
                .published_appearance_person(&scope, &session.member_id, None, request_now)
                .expect_err("old request clock reproduces the false future rejection")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        let live = PostgresPixelRoomStore::new(catalog.connect(&target).expect("live reader"))
            .with_snapshot_workspace_liveness();
        assert_eq!(
            live.published_appearance_person(&scope, &session.member_id, None, request_now)
                .expect("concurrent ACK remains connected"),
            person
        );
        assert!(
            live.published_appearance_publishers(&scope, request_now)
                .expect("current publisher qualification")
                .contains(&(session.member_id.clone(), device.clone()))
        );
        let request = ServerPixelRoomPresenceListRequest {
            session: scope.clone(),
            now_unix_ms: request_now,
        };
        let source = publication(&person);
        assert!(
            live.published_world_presences(&request, &source)
                .expect("current actor qualification")
                .actors
                .iter()
                .any(|actor| actor.actor_id == "owner")
        );

        let mut client = catalog
            .connect(&target)
            .expect("controlled evidence client");
        let boundary = ack_now + WORKSPACE_DISCONNECT_GRACE_MS;
        assert!(
            workspace_connected_member_ids(&mut client, &workspace, boundary)
                .expect("controlled twenty-minute boundary")
                .contains(&session.member_id)
        );
        assert!(
            !workspace_connected_member_ids(&mut client, &workspace, boundary + 1)
                .expect("controlled disconnect after boundary")
                .contains(&session.member_id)
        );
        let set_evidence = |client: &mut postgres::Client, evidence: u64| {
            client
                .execute(
                    "UPDATE yichen_server.member_device_interactions
                     SET last_successful_interaction_at_unix_ms=$3
                     WHERE workspace_id=$1 AND member_id=$2",
                    &[&workspace, &session.member_id, &(evidence as i64)],
                )
                .expect("isolated evidence fixture");
        };
        set_evidence(&mut client, native_now() + 60_000);
        assert_eq!(
            live.published_appearance_person(&scope, &session.member_id, None, request_now)
                .expect_err("actual future evidence stays forbidden")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        set_evidence(&mut client, native_now());
        let mut foreign_scope = scope.clone();
        foreign_scope.workspace_id = "0".repeat(32);
        assert!(
            live.published_appearance_person(&foreign_scope, &session.member_id, None, request_now)
                .is_err()
        );
        assert_eq!(
            live.published_world_presences(&request, &publication(&"7".repeat(64)))
                .expect_err("a different owner's source remains forbidden")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        client
            .execute(
                "UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=$3
             WHERE workspace_id=$1 AND member_id=$2",
                &[&workspace, &session.member_id, &(native_now() as i64)],
            )
            .expect("revoke isolated device");
        assert_eq!(
            live.published_appearance_person(&scope, &session.member_id, None, request_now)
                .expect_err("revoked device remains disconnected")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        assert!(
            live.published_appearance_publishers(&scope, request_now)
                .expect("revoked publishers")
                .is_empty()
        );
        client
            .execute(
                "UPDATE yichen_server.member_devices SET status='allowed',revoked_at_unix_ms=NULL
             WHERE workspace_id=$1 AND member_id=$2",
                &[&workspace, &session.member_id],
            )
            .expect("restore isolated device");
        set_evidence(
            &mut client,
            native_now() - WORKSPACE_DISCONNECT_GRACE_MS - 1,
        );
        assert_eq!(
            live.published_appearance_person(&scope, &session.member_id, None, request_now)
                .expect_err("expired connection stays hidden")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
        set_evidence(&mut client, native_now());
        client.execute(
            "UPDATE yichen_server.members SET status='suspended' WHERE workspace_id=$1 AND member_id=$2",
            &[&workspace,&session.member_id],
        ).expect("suspend isolated qualification");
        assert_eq!(
            live.published_appearance_person(&scope, &session.member_id, None, request_now)
                .expect_err("suspended qualification stays forbidden")
                .kind(),
            ServerPixelRoomErrorKind::AccessDenied
        );
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated database");
    assert_eq!(root.parent(), Some(temp.as_path()));
    assert!(
        root.file_name()
            .expect("owned root name")
            .to_string_lossy()
            .starts_with("yichen-workspace-liveness-")
    );
    fs::remove_dir_all(&root).expect("remove owned test data");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
