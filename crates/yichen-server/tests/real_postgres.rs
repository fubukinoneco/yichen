use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use base64ct::{Base64UrlUnpadded, Encoding};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    IdempotencyContext, IdempotencyResultOrigin, REMOTE_PROTOCOL_SUPPORT, RemoteHandshakeHello,
    RemoteHandshakeIntent, SERVER_POLICY_DEFAULT_GROUP_ID, SERVER_REGISTRATION_NICKNAME_FIELD_ID,
    SERVER_REGISTRATION_REASON_FIELD_ID, SERVER_REGISTRATION_SCHEMA_VERSION,
    SERVER_ROLE_CORE_ADMINISTRATOR_ID, SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS,
    ServerConversationDirectoryRequest, ServerConversationMessageSendRequest,
    ServerConversationMessageTarget, ServerConversationMessagesRequest,
    ServerConversationPixelRoomActivity, ServerConversationPixelRoomFurnitureId,
    ServerConversationPixelRoomProjection, ServerConversationPresenceDraft,
    ServerConversationPresenceState, ServerConversationPresenceUpdateRequest,
    ServerConversationPublicHistoryVisibility, ServerConversationReadRequest,
    ServerConversationSessionRequest, ServerConversationThreadKind,
    ServerConversationThreadListRequest, ServerForumAdminActor, ServerForumSessionRequest,
    ServerForumTagCreateRequest, ServerForumThreadCreateRequest, ServerMemberReviewRequest,
    ServerMemberRole, ServerMemberStatus, ServerPixelRoomAssetDeleteRequest,
    ServerPixelRoomAssetDescribeRequest, ServerPixelRoomAssetKind, ServerPixelRoomAssetPurpose,
    ServerPixelRoomAssetReadRangeRequest, ServerPixelRoomAssetState,
    ServerPixelRoomAssetUploadAbortRequest, ServerPixelRoomAssetUploadBeginRequest,
    ServerPixelRoomAssetUploadChunkRequest, ServerPixelRoomAssetUploadCommitRequest,
    ServerPixelRoomContentDeleteRequest, ServerPixelRoomContentModerateRequest,
    ServerPixelRoomContentPayload, ServerPixelRoomContentState,
    ServerPixelRoomContentUpsertRequest, ServerPixelRoomDocumentGetRequest,
    ServerPixelRoomDocumentUpdateRequest, ServerPixelRoomGridPoint,
    ServerPixelRoomPresenceActivity, ServerPixelRoomPresenceDraft,
    ServerPixelRoomPresenceListRequest, ServerPixelRoomPresenceUpdateRequest,
    ServerPixelRoomSessionRequest, ServerPixelRoomSnapshotRequest, ServerPixelRoomWorldActorKind,
    ServerPixelRoomWorldChannel, ServerPixelRoomWorldCharacterAction,
    ServerPixelRoomWorldDirection, ServerPixelRoomWorldPoint, ServerPixelRoomWorldPose,
    ServerPixelRoomWorldPresenceDraft, ServerPixelRoomWorldPresenceUpdateRequest,
    ServerPixelRoomWorldReadRequest, ServerPixelRoomWorldSaveMode,
    ServerPixelRoomWorldWritePartRequest, ServerRegistrationAnswer, ServerRegistrationApplication,
    ServerRegistrationApplicationClaims, ServerRegistrationApplicationStatus,
    ServerRegistrationDeviceType, ServerRegistrationFieldDefinition,
    ServerRegistrationFieldInputKind, ServerRegistrationPolicyUpdateRequest, ServerRoleKind,
    ServerSessionState, TraceContext, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION, default_server_registration_fields,
};
use yichen_identity::{
    DeviceRegistrationService, DeviceType, FormalIdentityPackageService, ProtectedSecretRef,
    ProtectedSecretStore, ProtectedSecretStoreError, ProtectedSecretStoreErrorKind,
    RegisteredDevice, SecretBytes, SecretInput, ServerRuntimeCredentialService,
    ServerRuntimeMaterialKind, ServerRuntimeSealedMaterial, SignatureDomain, SigningKeyHandle,
    UnlockedFormalIdentity,
};
use yichen_interconnect::{
    PinnedServerCertificate, RemoteChallengeService, ServerCertificateFingerprint,
    build_pinned_client_config, build_server_config, create_device_challenge_proof,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PostgresConversationStore, PostgresForumStore, PostgresMembershipStore, PostgresPixelRoomStore,
    PostgresPolicyStore, PostgresRegistrationStore, PostgresServerMonitorStore,
    PostgresServerStore, PostgresServerWorkspacePageStore, PostgresSessionStore,
    RegistrationRateLimiter, SERVER_LICENSE_FILE, SERVER_RUNTIME_DESCRIPTOR_FILE,
    SERVER_SIGNING_MATERIAL_FILE, ServerConversationErrorKind, ServerEntrySecretHashAlgorithm,
    ServerEntrySecretRecord, ServerForumErrorKind, ServerInitializationRequest,
    ServerInitializationService, ServerMembershipErrorKind, ServerMembershipService,
    ServerMonitorWarning, ServerMonitorWarningKind, ServerPixelRoomBeichenPresenceUpdate,
    ServerPixelRoomErrorKind, ServerRegistrationGateway, ServerSessionErrorKind,
    ServerSessionService, ServerWorkspacePageErrorKind, ServerWorkspacePageRequest,
    ServerWorkspaceState, ShortSessionRecord, TLS_PRIVATE_MATERIAL_FILE, server_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const CUSTOM_REGISTRATION_FIELD_ID: &str = "real_name";

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn local_stored_beichen_position_is_read_only_and_not_a_visibility_projection() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime")).canonicalize().unwrap();
    let root = std::env::temp_dir().join(format!("yichen-stored-position-{}-{}", std::process::id(), TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&root).unwrap(); let root = root.canonicalize().unwrap(); let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("x".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap(); manager.start().unwrap();
    eprintln!("owned_fixture_root={} loopback_port={:?} owned_pid={:?}", root.display(), manager.port(), manager.snapshot().operating_system_pid);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new("a".repeat(32)).unwrap(); let target = DatabaseTarget::workspace(&key);
        catalog.ensure_workspace_database(&key).unwrap(); catalog.apply_migrations(&target, &server_migration_set().unwrap()).unwrap();
        let mut audit = catalog.connect(&target).unwrap();
        audit.batch_execute("INSERT INTO yichen_server.workspaces(workspace_id,server_id,display_name,server_public_key,tls_certificate_sha256,license_expires_at_unix_ms,state,created_at_unix_ms,activated_at_unix_ms)
            VALUES(repeat('a',32),repeat('b',32),'Stored position fixture',repeat('1',64),repeat('2',64),1000000,'active',1000,1000);
            INSERT INTO yichen_server.server_roles(workspace_id,role_id,display_name,role_kind,role_rank,system_role,created_at_unix_ms,updated_at_unix_ms)
            VALUES(repeat('a',32),'member','Member','member',1,true,1000,1000);
            INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms)
            VALUES(repeat('c',32),repeat('a',32),repeat('b',32),repeat('3',64),'Synthetic member','member','active','[]',1,1000,1000);").unwrap();
        let store = PostgresPixelRoomStore::new(catalog.connect(&target).unwrap()); let workspace = "a".repeat(32); let member = "c".repeat(32);
        assert_eq!(store.stored_beichen_position_for_local_host(&workspace, &member).unwrap(), None);
        let count: i64 = audit.query_one("SELECT count(*) FROM yichen_server.pixel_room_world_presence", &[]).unwrap().get(0);
        assert_eq!(count, 0, "an absence read must not initialize placement");
        audit.batch_execute("INSERT INTO yichen_server.pixel_room_world_presence(workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,updated_at_unix_ms,expires_at_unix_ms,beichen_position_initialized,beichen_position_updated_at_unix_ms)
            VALUES(repeat('a',32),repeat('c',32),'beichen',repeat('c',32),'home',3,4,'standing','',2000,2000,true,1500);").unwrap();
        let snapshot = |client: &mut postgres::Client| -> String {
            client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p", &[]).unwrap().get(0)
        };
        let before = snapshot(&mut audit);
        for _ in 0..2 {
            let value = store.stored_beichen_position_for_local_host(&workspace, &member).unwrap().unwrap();
            assert_eq!(value.position, ServerPixelRoomGridPoint { column: 3, row: 4 });
            assert!(value.beichen_position_initialized); assert_eq!(value.updated_at_unix_ms, 2000);
            assert_eq!(value.beichen_position_updated_at_unix_ms, 1500);
            assert_eq!(snapshot(&mut audit), before, "reads retain every stored column even when presence has expired");
        }
        assert_eq!(store.stored_beichen_position_for_local_host(&"d".repeat(32), &member).unwrap_err().kind(), ServerPixelRoomErrorKind::NotFound);
        assert_eq!(store.stored_beichen_position_for_local_host(&workspace, "bad").unwrap_err().kind(), ServerPixelRoomErrorKind::InvalidInput);
        audit.batch_execute("UPDATE yichen_server.pixel_room_world_presence SET updated_at_unix_ms=2500,expires_at_unix_ms=2500").unwrap();
        let renewed = store.stored_beichen_position_for_local_host(&workspace, &member).unwrap().unwrap();
        assert_eq!(renewed.updated_at_unix_ms, 2500); assert_eq!(renewed.beichen_position_updated_at_unix_ms, 1500);
        audit.batch_execute("DROP TABLE yichen_server.pixel_room_world_presence CASCADE").unwrap();
        assert_eq!(store.stored_beichen_position_for_local_host(&workspace, &member).unwrap_err().kind(), ServerPixelRoomErrorKind::DatabaseFailure);
    }));
    manager.stop(StopReason::ApplicationShutdown).expect("owned fixture PG normal stop");
    assert!(!manager.owned_process_is_running().unwrap());
    eprintln!("owned_fixture_terminal=true");
    if let Err(error) = result { std::panic::resume_unwind(error); }
}

#[derive(Default)]
struct MemoryStore(Mutex<HashMap<String, Vec<u8>>>);

impl ProtectedSecretStore for MemoryStore {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().expect("store");
        if values
            .insert(reference.as_str().to_owned(), secret.expose().to_vec())
            .is_some()
        {
            return Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::AlreadyExists,
            ));
        }
        Ok(())
    }

    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError> {
        self.0
            .lock()
            .expect("store")
            .get(reference.as_str())
            .cloned()
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
            .and_then(|bytes| {
                SecretBytes::from_bytes(bytes).map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
                })
            })
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().expect("store").remove(reference.as_str());
        Ok(())
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn initializes_server_and_exercises_multi_device_membership_and_monitoring() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-server-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("x".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let catalog = manager.database_catalog().expect("catalog");

    // Production releases 1..3 could contain an active workspace/owner pair
    // before the owner had a member projection. Replaying the immutable history
    // without the compatibility hook reaches v14 and then fails atomically at
    // the migration-15 document attribution foreign key.
    let owner_upgrade_key =
        WorkspaceDatabaseKey::new("9".repeat(32)).expect("owner upgrade database key");
    let owner_upgrade_target = DatabaseTarget::workspace(&owner_upgrade_key);
    catalog
        .ensure_workspace_database(&owner_upgrade_key)
        .expect("owner upgrade database");
    let current_migrations = server_migration_set().expect("current server migrations");
    let latest_version = current_migrations
        .migrations()
        .last()
        .expect("migration")
        .version();
    let legacy_v3 = MigrationSet::new(
        current_migrations.module().clone(),
        current_migrations.migrations()[..3].to_vec(),
    )
    .expect("legacy v3 migration prefix");
    catalog
        .apply_migrations(&owner_upgrade_target, &legacy_v3)
        .expect("apply legacy v3 history");
    let mut owner_upgrade_schema = catalog
        .connect(&owner_upgrade_target)
        .expect("connect legacy owner schema");
    owner_upgrade_schema
        .batch_execute(
            "INSERT INTO yichen_server.workspaces (
                workspace_id, server_id, display_name, server_public_key,
                tls_certificate_sha256, license_expires_at_unix_ms, state,
                created_at_unix_ms, activated_at_unix_ms
             ) VALUES (
                repeat('6', 32), repeat('7', 32), 'Legacy owner server', repeat('1', 64),
                repeat('2', 64), 100000, 'active', 1000, 1100
             );
             INSERT INTO yichen_server.owners (
                workspace_id, person_id, identity_public_key, device_id,
                device_public_key, bound_at_unix_ms
             ) VALUES (
                repeat('6', 32), repeat('3', 64), repeat('4', 64),
                repeat('8', 32), repeat('5', 64), 1000
             );",
        )
        .expect("seed real v3 workspace and owner without a member");
    drop(owner_upgrade_schema);
    let immutable_history_without_hook = MigrationSet::new(
        current_migrations.module().clone(),
        current_migrations.migrations().to_vec(),
    )
    .expect("immutable history without compatibility hook");
    assert_eq!(
        catalog
            .apply_migrations(&owner_upgrade_target, &immutable_history_without_hook)
            .expect_err("unprepared migration 15 reproduces the released upgrade failure")
            .kind(),
        yichen_postgres_runtime::PostgresRuntimeErrorKind::MigrationApplyFailed
    );
    let failed_status = catalog
        .migration_status(&owner_upgrade_target, &current_migrations)
        .expect("status after atomic migration-15 failure");
    assert_eq!(failed_status.current_version, 14);
    let mut owner_upgrade_schema = catalog
        .connect(&owner_upgrade_target)
        .expect("inspect failed legacy upgrade");
    let owner_member_count: i64 = owner_upgrade_schema
        .query_one(
            "SELECT count(*) FROM yichen_server.members WHERE workspace_id = repeat('6', 32)",
            &[],
        )
        .expect("owner member count before prepared upgrade")
        .get(0);
    assert_eq!(owner_member_count, 0);
    let pixel_table_after_failure: Option<String> = owner_upgrade_schema
        .query_one(
            "SELECT to_regclass('yichen_server.pixel_room_documents')::text",
            &[],
        )
        .expect("pixel table after failed migration")
        .get(0);
    assert!(pixel_table_after_failure.is_none());
    drop(owner_upgrade_schema);

    let prepared_upgrade = catalog
        .apply_migrations(&owner_upgrade_target, &current_migrations)
        .expect("prepared v3 owner upgrade");
    assert_eq!(prepared_upgrade.previous_version, 14);
    assert_eq!(prepared_upgrade.current_version, latest_version);
    assert_eq!(
        prepared_upgrade.applied_versions,
        (15..=latest_version).collect::<Vec<_>>()
    );
    let mut owner_upgrade_schema = catalog
        .connect(&owner_upgrade_target)
        .expect("inspect prepared owner upgrade");
    let owner_principal_row = owner_upgrade_schema
        .query_one(
            "SELECT role, status, primary_role_id, policy_generation
             FROM yichen_server.members
             WHERE workspace_id = repeat('6', 32) AND member_id = repeat('6', 32)",
            &[],
        )
        .expect("materialized owner principal");
    let owner_principal: (String, String, String, i64) = (
        owner_principal_row.get(0),
        owner_principal_row.get(1),
        owner_principal_row.get(2),
        owner_principal_row.get(3),
    );
    assert_eq!(
        owner_principal,
        (
            "owner".to_owned(),
            "active".to_owned(),
            "core_administrator".to_owned(),
            1,
        )
    );
    let owner_projection_counts_row = owner_upgrade_schema
        .query_one(
            "SELECT
                (SELECT count(*) FROM yichen_server.member_devices
                 WHERE workspace_id = repeat('6', 32) AND member_id = repeat('6', 32)
                   AND status = 'allowed'),
                (SELECT count(*) FROM yichen_server.member_group_memberships
                 WHERE workspace_id = repeat('6', 32) AND member_id = repeat('6', 32)),
                (SELECT count(*) FROM yichen_server.pixel_room_documents
                 WHERE workspace_id = repeat('6', 32))",
            &[],
        )
        .expect("complete owner projection after upgrade");
    let owner_projection_counts: (i64, i64, i64) = (
        owner_projection_counts_row.get(0),
        owner_projection_counts_row.get(1),
        owner_projection_counts_row.get(2),
    );
    assert_eq!(owner_projection_counts, (1, 2, 1));
    drop(owner_upgrade_schema);
    assert!(
        catalog
            .apply_migrations(&owner_upgrade_target, &current_migrations)
            .expect("prepared owner upgrade is idempotent")
            .applied_versions
            .is_empty()
    );

    let upgrade_key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("upgrade database key");
    let upgrade_target = DatabaseTarget::workspace(&upgrade_key);
    catalog
        .ensure_workspace_database(&upgrade_key)
        .expect("upgrade database");
    let legacy_v15 = MigrationSet::new(
        current_migrations.module().clone(),
        current_migrations.migrations()[..15].to_vec(),
    )
    .expect("legacy v15 migration prefix");
    assert_eq!(
        catalog
            .apply_migrations(&upgrade_target, &legacy_v15)
            .expect("apply immutable server v15 history")
            .current_version,
        15
    );
    let mut legacy_schema = catalog
        .connect(&upgrade_target)
        .expect("connect legacy server v15 schema");
    let legacy_retirement_fixture = "INSERT INTO yichen_server.workspaces (
                workspace_id, server_id, display_name, server_public_key,
                tls_certificate_sha256, license_expires_at_unix_ms, state,
                created_at_unix_ms, activated_at_unix_ms
             ) VALUES (
                repeat('a', 32), repeat('b', 32), 'Legacy pixel room', repeat('1', 64),
                repeat('2', 64), 100000, 'active', 1, 2
             );
             INSERT INTO yichen_server.server_roles (
                workspace_id, role_id, display_name, role_kind, role_rank,
                system_role, created_at_unix_ms, updated_at_unix_ms
             ) VALUES (
                repeat('a', 32), 'member', 'Member', 'member', 100, true, 1, 1
             );
             INSERT INTO yichen_server.members (
                member_id, workspace_id, server_id, person_id, display_name,
                role, status, group_ids_json, policy_generation,
                created_at_unix_ms, updated_at_unix_ms, primary_role_id
             ) VALUES (
                repeat('c', 32), repeat('a', 32), repeat('b', 32), repeat('d', 64),
                'Legacy member', 'member', 'active', '[]', 1, 1, 1, 'member'
             );
             INSERT INTO yichen_server.pixel_room_assets (
                asset_id, workspace_id, owner_member_id, purpose, asset_kind,
                mime_type, display_name, byte_length, sha256, storage_key,
                state, created_at_unix_ms, updated_at_unix_ms
             ) VALUES (
                repeat('f', 32), repeat('a', 32), repeat('c', 32), 'content', 'video',
                'video/mp4', 'Legacy 40 MiB video', 41943040, repeat('1', 64),
                'postgres:legacy', 'pending', 10, 10
             );
             INSERT INTO yichen_server.pixel_room_asset_uploads (
                upload_id, workspace_id, owner_member_id, asset_id,
                expected_byte_length, received_byte_length, expected_sha256,
                state, created_at_unix_ms, updated_at_unix_ms, expires_at_unix_ms
             ) VALUES (
                repeat('2', 32), repeat('a', 32), repeat('c', 32), repeat('f', 32),
                41943040, 0, repeat('1', 64), 'open', 10, 10, 100000
             );
             INSERT INTO yichen_server.pixel_room_asset_upload_chunks (
                workspace_id, upload_id, chunk_index, byte_offset,
                chunk_bytes, chunk_sha256, created_at_unix_ms
             ) VALUES (
                repeat('a', 32), repeat('2', 32), 0, 0,
                decode(repeat('00', 51200), 'hex'), repeat('3', 64), 10
             );";
    legacy_schema
        .batch_execute(legacy_retirement_fixture)
        .expect("seed values legal under released migration 15 limits");
    drop(legacy_schema);
    let format_v23 = MigrationSet::new(
        current_migrations.module().clone(),
        current_migrations.migrations()[..23].to_vec(),
    )
    .expect("released format prefix");
    catalog
        .apply_migrations(&upgrade_target, &format_v23)
        .expect("upgrade old stores through v23");
    let mut format_schema = catalog
        .connect(&upgrade_target)
        .expect("format retirement fixture");
    let mut formal: serde_json::Value = serde_json::from_str(include_str!(
        "../../../apps/yichen-desktop-ui/src/modules/pixel-room/world-template.json"
    ))
    .expect("formal template");
    formal["revision"] = serde_json::json!(7);
    formal["name"] = serde_json::json!("Formal draft retained");
    formal["avatars"][0]["image"] =
        serde_json::json!({"kind":"asset","assetRef":"8".repeat(32),"width":24,"height":24});
    let mut future = formal.clone();
    future["schemaVersion"] = serde_json::json!(4);
    let formal_retirement_fixture = "INSERT INTO yichen_server.pixel_room_assets VALUES(repeat('8',32),repeat('a',32),repeat('c',32),'material','image','image/png','Formal image',1,repeat('1',64),'postgres:formal','ready',20,20);
        INSERT INTO yichen_server.pixel_room_world_asset_refs VALUES(repeat('a',32),'draft:'||repeat('c',32),repeat('8',32));
        INSERT INTO yichen_server.workspace_content_exports VALUES(repeat('a',32),'server.pixel_room',false,20,'[]');
        INSERT INTO yichen_server.pixel_room_system_presence VALUES(repeat('a',32),'beichen','Beichen',10,5,'status',NULL,'Passive preserved',20);";
    let seed_formal_retirement_fixture = |client: &mut postgres::Client, published: &str| {
        client
            .execute(
                "INSERT INTO yichen_server.pixel_room_world_documents VALUES(repeat('a',32),'draft:'||repeat('c',32),7,$1,repeat('c',32),20),(repeat('a',32),'published',7,$2,repeat('c',32),20)",
                &[&formal.to_string(), &published],
            )
            .expect("formal and guarded worlds");
        client
            .batch_execute(formal_retirement_fixture)
            .expect("formal asset, disabled export, passive projection");
    };
    // Snapshot business rows, excluding the runtime migration ledger that should advance.
    let snapshot_business_rows = |client: &mut postgres::Client| {
        client
            .query(
                "SELECT quote_ident(table_schema)||'.'||quote_ident(table_name) FROM information_schema.tables WHERE table_schema='yichen_server' AND table_type='BASE TABLE' AND table_name NOT IN ('pixel_room_world_documents','pixel_room_world_asset_refs','pixel_room_world_uploads','pixel_room_world_upload_parts') ORDER BY table_name",
                &[],
            )
            .expect("business table inventory")
            .into_iter()
            .map(|row| {
                let table: String = row.get(0);
                let snapshot: String = client
                    .query_one(
                        &format!("SELECT COALESCE(jsonb_agg(record ORDER BY record::text),'[]'::jsonb)::text FROM (SELECT to_jsonb(t)-'beichen_position_initialized'-'beichen_position_updated_at_unix_ms' AS record FROM {table} t) records"),
                        &[],
                    )
                    .expect("business rows snapshot")
                    .get(0);
                (table, snapshot)
            })
            .filter(|(_, snapshot)| snapshot != "[]")
            .collect::<Vec<_>>()
    };
    let mut unknown = formal.clone();
    unknown["schemaVersion"] = serde_json::json!("3");
    let mut legacy_published = formal.clone();
    legacy_published["schemaVersion"] = serde_json::json!(2);
    for (database_id, guarded_world) in [
        ("4".repeat(32), legacy_published.to_string()),
        ("d".repeat(32), future.to_string()),
        ("c".repeat(32), unknown.to_string()),
        ("b".repeat(32), "{malformed-json".to_owned()),
        (
            "7".repeat(32),
            r#"{"schemaVersion":3,"invalid":"\u0000"}"#.to_owned(),
        ),
        (
            "5".repeat(32),
            r#"{"schemaVersion":3,"invalid":1e1000000}"#.to_owned(),
        ),
    ] {
        let guarded_key = WorkspaceDatabaseKey::new(database_id).expect("guarded database key");
        let guarded_target = DatabaseTarget::workspace(&guarded_key);
        catalog
            .ensure_workspace_database(&guarded_key)
            .expect("guarded database");
        catalog
            .apply_migrations(&guarded_target, &legacy_v15)
            .expect("guarded v15 history");
        let mut guarded_schema = catalog.connect(&guarded_target).expect("guarded fixture");
        guarded_schema
            .batch_execute(legacy_retirement_fixture)
            .expect("guarded legacy fixture");
        catalog
            .apply_migrations(&guarded_target, &format_v23)
            .expect("guarded v23 history");
        seed_formal_retirement_fixture(&mut guarded_schema, &guarded_world);
        guarded_schema.batch_execute("INSERT INTO yichen_server.pixel_room_documents VALUES(repeat('a',32),1,1,'{}',repeat('c',32),20);
            INSERT INTO yichen_server.pixel_room_furniture_instances VALUES(repeat('a',32),'guarded-chair','chair',1,1,1,0);
            INSERT INTO yichen_server.pixel_room_member_presence VALUES(repeat('a',32),repeat('c',32),1,1,'furniture','guarded-chair','Member preserved',20,1000);
            UPDATE yichen_server.pixel_room_system_presence SET activity='furniture',furniture_instance_id='guarded-chair';
            INSERT INTO yichen_server.pixel_room_world_uploads VALUES(repeat('a',32),repeat('c',32),repeat('1',32),'draft',7,1,1,2,2,1000);
            INSERT INTO yichen_server.pixel_room_world_upload_parts VALUES(repeat('a',32),repeat('1',32),0,'{}');
            INSERT INTO yichen_server.pixel_room_world_presence (workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,updated_at_unix_ms,expires_at_unix_ms)
                VALUES(repeat('a',32),repeat('c',32),'member',repeat('1',32),'home',10,13,'standing','World presence preserved',20,1000);
            INSERT INTO yichen_server.pixel_room_world_presence_views VALUES(repeat('a',32),repeat('c',32),'member',repeat('1',32),20,1000);").expect("guarded room attachment and staging rows");
        let before = snapshot_business_rows(&mut guarded_schema);
        let guarded_report = catalog
            .apply_migrations(&guarded_target, &current_migrations)
            .expect("unsupported room format does not block global migrations");
        assert_eq!(guarded_report.previous_version, 23);
        assert_eq!(guarded_report.current_version, latest_version);
        assert_eq!(
            guarded_report.applied_versions,
            (24..=latest_version).collect::<Vec<_>>()
        );
        assert_eq!(
            snapshot_business_rows(&mut guarded_schema),
            before,
            "obsolete layout retirement preserves all other business rows and uploaded bytes"
        );
        for table in [
            "pixel_room_world_documents",
            "pixel_room_world_asset_refs",
            "pixel_room_world_uploads",
            "pixel_room_world_upload_parts",
        ] {
            assert_eq!(
                guarded_schema
                    .query_one(&format!("SELECT count(*) FROM yichen_server.{table}"), &[])
                    .expect("only obsolete world rows retired")
                    .get::<_, i64>(0),
                0
            );
        }
        assert_eq!(
            guarded_schema
                .query_one(
                    "SELECT count(*) FROM pg_trigger WHERE tgname='pixel_room_retirement_guard'",
                    &[]
                )
                .expect("transactional guards removed")
                .get::<_, i64>(0),
            0
        );
        assert!(
            catalog
                .apply_migrations(&guarded_target, &current_migrations)
                .expect("skipped retirement is a completed migration")
                .applied_versions
                .is_empty()
        );
    }
    let mut retired = formal.clone();
    retired["schemaVersion"] = serde_json::json!(2);
    seed_formal_retirement_fixture(&mut format_schema, &retired.to_string());
    drop(format_schema);
    let upgrade_report = catalog
        .apply_migrations(&upgrade_target, &current_migrations)
        .expect("upgrade server v15 history through forward migrations");
    assert_eq!(upgrade_report.previous_version, 23);
    assert_eq!(upgrade_report.current_version, latest_version);
    assert_eq!(
        upgrade_report.applied_versions,
        (24..=latest_version).collect::<Vec<_>>()
    );
    let mut upgraded_schema = catalog
        .connect(&upgrade_target)
        .expect("connect upgraded server schema");
    let retired_asset_count: i64 = upgraded_schema
        .query_one(
            "SELECT count(*) FROM yichen_server.pixel_room_assets
             WHERE asset_id = repeat('f', 32)",
            &[],
        )
        .expect("uploaded video preserved")
        .get(0);
    assert_eq!(retired_asset_count, 1);
    let retired_chunk_count: i64 = upgraded_schema
        .query_one(
            "SELECT count(*)
             FROM yichen_server.pixel_room_asset_upload_chunks
             WHERE upload_id = repeat('2', 32) AND chunk_index = 0",
            &[],
        )
        .expect("uploaded bytes preserved")
        .get(0);
    assert_eq!(retired_chunk_count, 1);
    assert_eq!(upgraded_schema.query_one("SELECT octet_length(chunk_bytes) FROM yichen_server.pixel_room_asset_upload_chunks", &[]).expect("original bytes preserved").get::<_,i32>(0), 51200);
    assert_eq!(
        upgraded_schema
            .query_one(
                "SELECT count(*) FROM yichen_server.pixel_room_world_documents",
                &[]
            )
            .expect("obsolete PG layouts removed")
            .get::<_, i64>(0),
        0
    );
    assert_eq!(upgraded_schema.query_one("SELECT asset_id FROM yichen_server.pixel_room_assets WHERE asset_id=repeat('8',32)", &[]).expect("formal image retained").get::<_,String>(0), "8".repeat(32));
    assert!(!upgraded_schema.query_one("SELECT enabled FROM yichen_server.workspace_content_exports WHERE content_id='server.pixel_room'", &[]).expect("enable flag retained").get::<_,bool>(0));
    assert_eq!(
        upgraded_schema
            .query_one(
                "SELECT status_text FROM yichen_server.pixel_room_system_presence",
                &[]
            )
            .expect("passive state retained")
            .get::<_, String>(0),
        "Passive preserved"
    );
    assert_eq!(
        upgraded_schema
            .query_one("SELECT count(*) FROM yichen_server.members", &[])
            .expect("membership retained")
            .get::<_, i64>(0),
        1
    );
    let unvalidated_pixel_constraints: i64 = upgraded_schema
        .query_one(
            "SELECT count(*) FROM pg_constraint
             WHERE connamespace = 'yichen_server'::regnamespace
               AND conname IN (
                   'pixel_room_assets_byte_length_check',
                   'pixel_room_asset_uploads_expected_byte_length_check',
                   'pixel_room_asset_upload_chunks_chunk_bytes_check'
               )
               AND NOT convalidated",
            &[],
        )
        .expect("legacy-compatible pixel asset constraints")
        .get(0);
    assert_eq!(unvalidated_pixel_constraints, 3);
    let rejected_new_oversize = upgraded_schema.execute(
        "INSERT INTO yichen_server.pixel_room_assets (
            asset_id, workspace_id, owner_member_id, purpose, asset_kind,
            mime_type, display_name, byte_length, sha256, storage_key,
            state, created_at_unix_ms, updated_at_unix_ms
         ) VALUES (
            repeat('4', 32), repeat('a', 32), repeat('c', 32), 'content', 'video',
            'video/mp4', 'Rejected new 40 MiB video', 41943040, repeat('4', 64),
            'postgres:new-oversize', 'pending', 20, 20
         )",
        &[],
    );
    assert!(rejected_new_oversize.is_err());
    let replay_scope_constraint: String = upgraded_schema
        .query_one(
            "SELECT pg_get_constraintdef(oid)
             FROM pg_constraint
             WHERE connamespace = 'yichen_server'::regnamespace
               AND conrelid = 'yichen_server.remote_capability_replays'::regclass
               AND conname = 'remote_capability_replays_operation_check'",
            &[],
        )
        .expect("resource replay scope constraint")
        .get(0);
    assert!(replay_scope_constraint.contains("workspace.capability.invoke"));
    assert!(replay_scope_constraint.contains("workspace.resource.invoke"));
    let updater_foreign_key_exists: bool = upgraded_schema
        .query_one(
            "SELECT EXISTS (
                SELECT 1 FROM pg_constraint
                WHERE connamespace = 'yichen_server'::regnamespace
                  AND conrelid = 'yichen_server.pixel_room_documents'::regclass
                  AND conname = 'pixel_room_documents_workspace_id_updated_by_member_id_fkey'
             )",
            &[],
        )
        .expect("document updater audit constraint")
        .get(0);
    assert!(!updater_foreign_key_exists);
    drop(upgraded_schema);

    let identity_path = root.join("owner.yid");
    let device_path = root.join("owner.ydevice");
    let password = SecretInput::from_utf8("correct horse battery staple".into()).expect("password");
    let identity_service = FormalIdentityPackageService::new();
    let mut creation = identity_service
        .create_at_path(&identity_path, "owner-account", "Owner", &password, 1_000)
        .expect("identity");
    creation.confirm_backup();
    let unlocked = creation.into_unlocked().expect("confirmed identity");
    let secrets = MemoryStore::default();
    let device = DeviceRegistrationService::new(&secrets)
        .register_current_device(
            &device_path,
            &unlocked,
            "Owner desktop",
            DeviceType::Desktop,
            2_000,
        )
        .expect("device");
    let server_root = root.join("server-workspace");
    let initialized = ServerInitializationService::new(&secrets)
        .initialize(
            &server_root,
            &catalog,
            unlocked.identity(),
            &device,
            &ServerInitializationRequest {
                display_name: "Family server".into(),
                candidate_addresses: vec!["https://127.0.0.1:28451".into()],
                created_at_unix_ms: 3_000,
                license_expires_at_unix_ms: Some(86_403_000),
            },
        )
        .expect("server initialization");

    assert_eq!(initialized.workspace.state, ServerWorkspaceState::Active);
    assert_eq!(
        initialized.owner.person_id,
        unlocked.identity().person_id().as_str()
    );
    for file in [
        SERVER_RUNTIME_DESCRIPTOR_FILE,
        SERVER_SIGNING_MATERIAL_FILE,
        TLS_PRIVATE_MATERIAL_FILE,
        SERVER_LICENSE_FILE,
    ] {
        assert!(server_root.join(file).is_file(), "missing {file}");
    }

    let key = WorkspaceDatabaseKey::new(initialized.database_key().to_owned()).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let server_store = PostgresServerStore::new(catalog.connect(&target).expect("connect"));
    assert_eq!(
        server_store
            .workspace(&initialized.workspace.workspace_id)
            .expect("workspace")
            .state,
        ServerWorkspaceState::Active
    );
    assert_eq!(
        server_store
            .owner(&initialized.workspace.workspace_id)
            .expect("owner")
            .device_id,
        device.license().device_id().as_str()
    );
    let mut schema_client = catalog.connect(&target).expect("schema verification");
    let interaction_table: Option<String> = schema_client
        .query_one(
            "SELECT to_regclass('yichen_server.member_device_interactions')::text",
            &[],
        )
        .expect("interaction table query")
        .get(0);
    assert_eq!(
        interaction_table.as_deref(),
        Some("yichen_server.member_device_interactions")
    );
    let hash_algorithm_column: bool = schema_client
        .query_one(
            "SELECT EXISTS (
                SELECT 1 FROM information_schema.columns
                WHERE table_schema = 'yichen_server'
                  AND table_name = 'registration_entry_secrets'
                  AND column_name = 'hash_algorithm'
             )",
            &[],
        )
        .expect("entry secret schema query")
        .get(0);
    assert!(hash_algorithm_column);

    let runtime_service = ServerRuntimeCredentialService::new(&secrets);
    let active_runtime = runtime_service
        .load_active(&server_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
        .expect("runtime credential");
    let signing_material = ServerRuntimeSealedMaterial::from_bytes(
        &fs::read(server_root.join(SERVER_SIGNING_MATERIAL_FILE)).expect("signing material"),
    )
    .expect("sealed signing material");
    assert_eq!(
        signing_material.kind(),
        ServerRuntimeMaterialKind::ServerSigningKey
    );
    let signing_key = SigningKeyHandle::from_secret_bytes(
        active_runtime
            .unseal_material(&signing_material)
            .expect("server signing key"),
    )
    .expect("signing key");
    assert_eq!(
        hex(signing_key.public_key().as_bytes()),
        initialized.license.claims.server_public_key
    );

    let bootstrap_membership =
        PostgresMembershipStore::new(catalog.connect(&target).expect("owner membership"));
    let initialized_owner = bootstrap_membership
        .ensure_owner_principal(&initialized.workspace.workspace_id, 3_100)
        .expect("new server owner principal");
    assert_eq!(
        initialized_owner.member_id,
        initialized.workspace.workspace_id
    );
    assert_eq!(initialized_owner.role, ServerMemberRole::Owner);
    assert_eq!(initialized_owner.primary_role_id, "core_administrator");
    assert_eq!(
        bootstrap_membership
            .ensure_owner_principal(&initialized.workspace.workspace_id, 3_200)
            .expect("idempotent new owner repair"),
        initialized_owner
    );
    let interrupted_extra_device_id = "c1".repeat(16);
    let interrupted_extra_device_key = "c2".repeat(32);
    let interrupted_session_id = "c3".repeat(16);
    schema_client
        .execute(
            "INSERT INTO yichen_server.member_devices (
                 workspace_id, member_id, device_id, device_public_key, device_name,
                 device_type, status, added_at_unix_ms, revoked_at_unix_ms
             ) VALUES ($1, $1, $2, $3, 'Interrupted migration device',
                       'desktop', 'allowed', 3210, NULL)",
            &[
                &initialized.workspace.workspace_id,
                &interrupted_extra_device_id,
                &interrupted_extra_device_key,
            ],
        )
        .expect("interrupted owner device fixture");
    schema_client
        .execute(
            "INSERT INTO yichen_server.short_sessions (
                 session_id, workspace_id, server_id, member_id, person_id, device_id,
                 policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                 idle_expires_at_unix_ms, expires_at_unix_ms
             ) VALUES ($1, $2, $3, $2, $4, $5, 1, 'active', 3220, 3220, 10000, 20000)",
            &[
                &interrupted_session_id,
                &initialized.workspace.workspace_id,
                &initialized.workspace.server_id,
                &initialized.owner.person_id,
                &interrupted_extra_device_id,
            ],
        )
        .expect("interrupted owner session fixture");
    let hardened_owner = bootstrap_membership
        .ensure_owner_principal(&initialized.workspace.workspace_id, 3_250)
        .expect("interrupted owner repair");
    assert_eq!(hardened_owner.policy_generation, 2);
    let interrupted_device_status: String = schema_client
        .query_one(
            "SELECT status FROM yichen_server.member_devices
             WHERE member_id = $1 AND device_id = $2",
            &[
                &initialized.workspace.workspace_id,
                &interrupted_extra_device_id,
            ],
        )
        .expect("interrupted owner device status")
        .get(0);
    assert_eq!(interrupted_device_status, "revoked");
    let interrupted_session_state: String = schema_client
        .query_one(
            "SELECT state FROM yichen_server.short_sessions WHERE session_id = $1",
            &[&interrupted_session_id],
        )
        .expect("interrupted owner session state")
        .get(0);
    assert_eq!(interrupted_session_state, "revoked");
    drop(bootstrap_membership);

    // Recreate the shape of a pre-owner-projection database: the server owner's
    // identity was already an ordinary member and had another allowed device/card.
    // Repair must retain the unique member ID without letting that older device or
    // its generation-1 bearer session inherit owner authority.
    schema_client
        .execute(
            "DELETE FROM yichen_server.members WHERE member_id = $1",
            &[&initialized.workspace.workspace_id],
        )
        .expect("remove formal owner fixture");
    let legacy_owner_member_id = "d0".repeat(16);
    let legacy_extra_device_id = "d1".repeat(16);
    let legacy_extra_device_key = "d2".repeat(32);
    let legacy_session_id = "d3".repeat(16);
    schema_client
        .execute(
            "INSERT INTO yichen_server.members (
                 member_id, workspace_id, server_id, person_id, display_name, role, status,
                 group_ids_json, policy_generation, created_at_unix_ms, updated_at_unix_ms,
                 primary_role_id
             ) VALUES ($1, $2, $3, $4, 'Legacy owner member', 'member', 'active',
                       '[\"all_members\",\"member\"]', 2, 3300, 3300, 'member')",
            &[
                &legacy_owner_member_id,
                &initialized.workspace.workspace_id,
                &initialized.workspace.server_id,
                &initialized.owner.person_id,
            ],
        )
        .expect("legacy member fixture");
    for (device_id, public_key, name) in [
        (
            initialized.owner.device_id.as_str(),
            initialized.owner.device_public_key.as_str(),
            "Bound owner device",
        ),
        (
            legacy_extra_device_id.as_str(),
            legacy_extra_device_key.as_str(),
            "Legacy extra device",
        ),
    ] {
        schema_client
            .execute(
                "INSERT INTO yichen_server.member_devices (
                     workspace_id, member_id, device_id, device_public_key, device_name,
                     device_type, status, added_at_unix_ms, revoked_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, 'desktop', 'allowed', 3300, NULL)",
                &[
                    &initialized.workspace.workspace_id,
                    &legacy_owner_member_id,
                    &device_id,
                    &public_key,
                    &name,
                ],
            )
            .expect("legacy device fixture");
    }
    for group_id in ["all_members", "member"] {
        schema_client
            .execute(
                "INSERT INTO yichen_server.member_group_memberships (
                     workspace_id, member_id, group_id
                 ) VALUES ($1, $2, $3)",
                &[
                    &initialized.workspace.workspace_id,
                    &legacy_owner_member_id,
                    &group_id,
                ],
            )
            .expect("legacy group fixture");
    }
    schema_client
        .execute(
            "INSERT INTO yichen_server.short_sessions (
                 session_id, workspace_id, server_id, member_id, person_id, device_id,
                 policy_generation, state, created_at_unix_ms, last_seen_at_unix_ms,
                 idle_expires_at_unix_ms, expires_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, 2, 'active', 3350, 3350, 10000, 20000)",
            &[
                &legacy_session_id,
                &initialized.workspace.workspace_id,
                &initialized.workspace.server_id,
                &legacy_owner_member_id,
                &initialized.owner.person_id,
                &legacy_extra_device_id,
            ],
        )
        .expect("legacy bearer session fixture");

    let repaired_membership =
        PostgresMembershipStore::new(catalog.connect(&target).expect("repair membership"));
    let repaired_owner = repaired_membership
        .ensure_owner_principal(&initialized.workspace.workspace_id, 3_400)
        .expect("legacy owner principal repair");
    assert_eq!(repaired_owner.member_id, legacy_owner_member_id);
    assert_eq!(repaired_owner.role, ServerMemberRole::Owner);
    assert_eq!(repaired_owner.primary_role_id, "core_administrator");
    assert_eq!(repaired_owner.policy_generation, 3);
    let legacy_device_status: String = schema_client
        .query_one(
            "SELECT status FROM yichen_server.member_devices
             WHERE member_id = $1 AND device_id = $2",
            &[&legacy_owner_member_id, &legacy_extra_device_id],
        )
        .expect("legacy device status")
        .get(0);
    assert_eq!(legacy_device_status, "revoked");
    let legacy_session_state: String = schema_client
        .query_one(
            "SELECT state FROM yichen_server.short_sessions WHERE session_id = $1",
            &[&legacy_session_id],
        )
        .expect("legacy session state")
        .get(0);
    assert_eq!(legacy_session_state, "revoked");
    assert_eq!(
        repaired_membership
            .ensure_owner_principal(&initialized.workspace.workspace_id, 3_450)
            .expect("idempotent legacy repair"),
        repaired_owner
    );

    let owner_sessions =
        PostgresSessionStore::new(catalog.connect(&target).expect("owner sessions"));
    let owner_session = owner_sessions
        .establish_owner_local(
            &initialized.workspace.workspace_id,
            &initialized.owner.person_id,
            &initialized.owner.device_id,
            3_500,
        )
        .expect("owner local session");
    let reused_owner_session = owner_sessions
        .establish_owner_local(
            &initialized.workspace.workspace_id,
            &initialized.owner.person_id,
            &initialized.owner.device_id,
            3_600,
        )
        .expect("reused owner local session");
    assert_eq!(reused_owner_session.session_id, owner_session.session_id);
    assert_eq!(
        reused_owner_session.idle_expires_at_unix_ms,
        3_600 + SERVER_SESSION_DEFAULT_IDLE_TIMEOUT_MS
    );
    assert_eq!(
        reused_owner_session.expires_at_unix_ms,
        owner_session.expires_at_unix_ms
    );

    let owner_forum = PostgresForumStore::new(catalog.connect(&target).expect("owner forum"));
    let owner_forum_session = ServerForumSessionRequest {
        workspace_id: reused_owner_session.workspace_id.clone(),
        session_id: reused_owner_session.session_id.clone(),
        member_id: reused_owner_session.member_id.clone(),
        session_policy_generation: reused_owner_session.policy_generation,
    };
    let boards = owner_forum
        .list_boards(&owner_forum_session)
        .expect("owner reads forum locally");
    assert_eq!(boards.len(), 1);
    let forum_actor = ServerForumAdminActor {
        workspace_id: initialized.workspace.workspace_id.clone(),
        actor_person_id: initialized.owner.person_id.clone(),
        actor_device_id: initialized.owner.device_id.clone(),
        updated_at_unix_ms: 3_680,
    };
    let planning_tag = owner_forum
        .create_tag(&ServerForumTagCreateRequest {
            actor: forum_actor.clone(),
            label: "Planning".to_owned(),
        })
        .expect("owner creates a production forum tag");
    assert_eq!(
        owner_forum
            .list_tags(&owner_forum_session)
            .expect("member-facing tag list"),
        vec![planning_tag.clone()]
    );
    schema_client
        .execute(
            "DELETE FROM yichen_server.forum_settings WHERE workspace_id = $1",
            &[&initialized.workspace.workspace_id],
        )
        .expect("remove forum settings to exercise fail-closed reads");
    assert_eq!(
        owner_forum
            .list_boards(&owner_forum_session)
            .expect_err("forum store must reject missing settings")
            .kind(),
        ServerForumErrorKind::CorruptRecord
    );
    assert_eq!(
        PostgresServerWorkspacePageStore::new(
            catalog
                .connect(&target)
                .expect("forum page fail-closed connection"),
        )
        .page_for_session(&ServerWorkspacePageRequest {
            workspace_id: owner_forum_session.workspace_id.clone(),
            session_id: owner_forum_session.session_id.clone(),
            member_id: owner_forum_session.member_id.clone(),
            session_policy_generation: owner_forum_session.session_policy_generation,
        })
        .expect_err("workspace page must share the forum store's fail-closed setting")
        .kind(),
        ServerWorkspacePageErrorKind::CorruptRecord
    );
    schema_client
        .execute(
            "INSERT INTO yichen_server.forum_settings (
                workspace_id, enabled, updated_at_unix_ms
             ) VALUES ($1, true, $2)",
            &[&initialized.workspace.workspace_id, &3_690_i64],
        )
        .expect("restore forum settings after fail-closed check");
    let (owner_thread, owner_first_post) = owner_forum
        .create_thread(&ServerForumThreadCreateRequest {
            session: owner_forum_session.clone(),
            board_id: boards[0].board_id.clone(),
            title: "Owner local path".to_owned(),
            body_text: "This write uses the embedded PostgreSQL adapter.".to_owned(),
            tag_ids: vec![planning_tag.tag_id.clone()],
            resource_quotes: Vec::new(),
            created_at_unix_ms: 3_700,
        })
        .expect("owner writes forum locally");
    assert_eq!(owner_thread.author_member_id, repaired_owner.member_id);
    assert_eq!(owner_thread.tag_ids, vec![planning_tag.tag_id]);
    assert_eq!(owner_thread.tag_labels, vec![planning_tag.label]);
    assert_eq!(owner_first_post.author_member_id, repaired_owner.member_id);
    assert_eq!(
        owner_forum
            .latest_posts(&owner_forum_session, 8)
            .expect("owner reads the local write")[0]
            .post_id,
        owner_first_post.post_id
    );
    owner_sessions
        .record_successful_interaction(&owner_session.session_id, 3_750)
        .expect("owner local interaction");

    let tls_material = ServerRuntimeSealedMaterial::from_bytes(
        &fs::read(server_root.join(TLS_PRIVATE_MATERIAL_FILE)).expect("TLS material"),
    )
    .expect("sealed TLS material");
    let tls_key = active_runtime
        .unseal_material(&tls_material)
        .expect("TLS key");
    let certificate =
        Base64UrlUnpadded::decode_vec(&initialized.license.claims.tls_certificate_der_base64)
            .expect("certificate");
    build_server_config(&certificate, &tls_key).expect("server TLS config");
    let pinned = PinnedServerCertificate::new(
        &initialized.license.claims.server_id,
        certificate,
        ServerCertificateFingerprint::parse(
            initialized.license.claims.tls_certificate_sha256.clone(),
        )
        .expect("fingerprint"),
    )
    .expect("pinned certificate");
    build_pinned_client_config(&pinned).expect("client TLS config");

    let member_identity_path = root.join("member.yid");
    let member_password =
        SecretInput::from_utf8("member correct horse battery staple".into()).expect("password");
    let mut member_creation = identity_service
        .create_at_path(
            &member_identity_path,
            "member-account",
            "Family member",
            &member_password,
            4_000,
        )
        .expect("member identity");
    member_creation.confirm_backup();
    let member_identity = member_creation
        .into_unlocked()
        .expect("confirmed member identity");
    let device_service = DeviceRegistrationService::new(&secrets);
    let first_member_device = device_service
        .register_current_device(
            &root.join("member-first.ydevice"),
            &member_identity,
            "Member desktop",
            DeviceType::Desktop,
            5_000,
        )
        .expect("first member device");
    let second_member_device = device_service
        .register_current_device(
            &root.join("member-second.ydevice"),
            &member_identity,
            "Member laptop",
            DeviceType::Laptop,
            6_000,
        )
        .expect("second member device");

    let registration_store =
        PostgresRegistrationStore::new(catalog.connect(&target).expect("registration connection"));
    let initial_policy = registration_store
        .registration_policy(&initialized.workspace.workspace_id)
        .expect("initial registration policy");
    assert_eq!(initial_policy.revision, 1);
    assert!(!initial_policy.password_required);
    let entry_secret =
        SecretBytes::from_bytes(b"shared server entry secret".to_vec()).expect("entry secret");
    let entry_secret_record = ServerEntrySecretRecord::create(
        initialized.workspace.workspace_id.clone(),
        &entry_secret,
        7_000,
    )
    .expect("entry secret record");
    registration_store
        .upsert_entry_secret(&entry_secret_record)
        .expect("store entry secret");
    let policy_after_secret = registration_store
        .registration_policy(&initialized.workspace.workspace_id)
        .expect("policy after password storage");
    assert_eq!(policy_after_secret.revision, initial_policy.revision);
    assert!(!policy_after_secret.password_required);
    let stored_entry_secret = registration_store
        .entry_secret(&initialized.workspace.workspace_id)
        .expect("load entry secret");
    assert_eq!(
        stored_entry_secret.hash_algorithm,
        ServerEntrySecretHashAlgorithm::Argon2idV1
    );
    assert!(
        stored_entry_secret
            .verify(&entry_secret)
            .expect("verify secret")
    );
    let mut registration_fields = default_server_registration_fields();
    registration_fields.push(ServerRegistrationFieldDefinition {
        field_id: CUSTOM_REGISTRATION_FIELD_ID.to_owned(),
        title: "真实姓名：".to_owned(),
        description: "服务器所有者自定义的必填信息".to_owned(),
        required: true,
        input_kind: ServerRegistrationFieldInputKind::ShortText,
        sort_order: 30,
    });
    let registration_policy = registration_store
        .configure_registration_policy(&ServerRegistrationPolicyUpdateRequest {
            workspace_id: initialized.workspace.workspace_id.clone(),
            actor_person_id: unlocked.identity().person_id().as_str().to_owned(),
            actor_device_id: device.license().device_id().as_str().to_owned(),
            expected_revision: policy_after_secret.revision,
            password_required: true,
            fields: registration_fields,
            updated_at_unix_ms: 7_100,
        })
        .expect("require the stored password");
    assert!(registration_policy.password_required);
    assert_eq!(
        registration_policy.revision,
        policy_after_secret.revision + 1
    );

    let limiter = RegistrationRateLimiter::default();
    let registration_gateway = ServerRegistrationGateway::new(&registration_store, &limiter);
    let first_application = registration_application(
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &member_identity,
        &first_member_device,
        registration_policy.revision,
        "11".repeat(16),
        8_000..200_000,
    );
    let first_submission = registration_gateway
        .submit(
            "integration-first-device",
            &entry_secret,
            &first_application,
            8_100,
        )
        .expect("first registration submission");
    assert_eq!(
        first_submission.status,
        ServerRegistrationApplicationStatus::PendingReview
    );
    let first_application_id = first_submission
        .application_id
        .as_ref()
        .expect("accepted application id")
        .clone();
    let cloned_applications = [
        (
            "f1".repeat(16),
            "a1".repeat(32),
            "b1".repeat(16),
            "c1".repeat(32),
            "Valid clone",
            1_i64,
        ),
        (
            "f2".repeat(16),
            "a2".repeat(32),
            "b2".repeat(16),
            "c2".repeat(32),
            "Corrupt clone",
            2_i64,
        ),
    ];
    for (application_id, person_id, device_id, request_fingerprint, display_name, offset) in
        &cloned_applications
    {
        schema_client
            .execute(
                "INSERT INTO yichen_server.registration_applications (
                     application_id, workspace_id, server_id, person_id,
                     identity_public_key, display_name, device_id, device_public_key,
                     device_name, device_type, device_license_base64, client_note, status,
                     request_fingerprint, submitted_at_unix_ms, updated_at_unix_ms,
                     expires_at_unix_ms, registration_policy_revision
                 )
                 SELECT $1, workspace_id, server_id, $2, identity_public_key, $5,
                        $3, device_public_key, device_name, device_type,
                        device_license_base64, client_note, status, $4,
                        submitted_at_unix_ms + $6, updated_at_unix_ms + $6,
                        expires_at_unix_ms, registration_policy_revision
                 FROM yichen_server.registration_applications
                 WHERE application_id = $7",
                &[
                    application_id,
                    person_id,
                    device_id,
                    request_fingerprint,
                    display_name,
                    offset,
                    &first_application_id,
                ],
            )
            .expect("clone pending application");
        schema_client
            .execute(
                "INSERT INTO yichen_server.registration_application_answers (
                     application_id, field_id, title_snapshot, answer_text
                 )
                 SELECT $1, field_id, title_snapshot, answer_text
                 FROM yichen_server.registration_application_answers
                 WHERE application_id = $2",
                &[application_id, &first_application_id],
            )
            .expect("clone pending application answers");
    }
    schema_client
        .execute(
            "UPDATE yichen_server.registration_application_answers
             SET title_snapshot = E'broken\\nlabel'
             WHERE application_id = $1 AND field_id = $2",
            &[
                &cloned_applications[1].0,
                &SERVER_REGISTRATION_NICKNAME_FIELD_ID,
            ],
        )
        .expect("install a row-level corruption fixture");
    let monitor_store =
        PostgresServerMonitorStore::new(catalog.connect(&target).expect("monitor connection"));
    let pending_snapshot = monitor_store
        .snapshot(&initialized.workspace.workspace_id, 20)
        .expect("pending monitor snapshot");
    assert_eq!(pending_snapshot.pending_applications.len(), 2);
    assert!(
        pending_snapshot
            .pending_applications
            .iter()
            .any(|application| application.application_id == cloned_applications[0].0)
    );
    assert_eq!(
        pending_snapshot.warnings,
        vec![ServerMonitorWarning {
            kind: ServerMonitorWarningKind::PendingApplicationSkipped,
            skipped_records: 1,
        }]
    );
    let pending_answers = &pending_snapshot
        .pending_applications
        .iter()
        .find(|application| application.application_id == first_application_id)
        .expect("original pending application")
        .answers;
    assert_eq!(pending_answers.len(), 3);
    assert_eq!(
        pending_answers[0].field_id,
        SERVER_REGISTRATION_REASON_FIELD_ID
    );
    assert_eq!(pending_answers[0].title, "申请原因：");
    assert_eq!(
        pending_answers[0].value,
        "Integration test membership request"
    );
    assert_eq!(pending_answers[1].field_id, CUSTOM_REGISTRATION_FIELD_ID);
    assert_eq!(pending_answers[1].title, "真实姓名：");
    assert_eq!(pending_answers[1].value, "Test User");
    assert_eq!(
        pending_answers[2].field_id,
        SERVER_REGISTRATION_NICKNAME_FIELD_ID
    );
    assert_eq!(pending_answers[2].title, "用户昵称：");
    assert_eq!(
        pending_answers[2].value,
        member_identity.identity().display_name()
    );
    assert!(
        pending_answers
            .iter()
            .all(|answer| !answer.value.contains("shared server entry secret"))
    );
    for (application_id, ..) in &cloned_applications {
        schema_client
            .execute(
                "DELETE FROM yichen_server.registration_applications
                 WHERE application_id = $1",
                &[application_id],
            )
            .expect("remove monitor corruption fixture");
    }

    let membership_store =
        PostgresMembershipStore::new(catalog.connect(&target).expect("membership connection"));
    let membership_service = ServerMembershipService::new(&membership_store, &signing_key);
    let first_card = membership_service
        .approve(&ServerMemberReviewRequest {
            application_id: first_submission
                .application_id
                .expect("first application id"),
            reviewer_person_id: unlocked.identity().person_id().as_str().to_owned(),
            reviewer_device_id: device.license().device_id().as_str().to_owned(),
            approve: true,
            primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.to_owned(),
            group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.to_owned()],
            decided_at_unix_ms: 9_000,
            member_card_expires_at_unix_ms: 10_000_000,
        })
        .expect("approve first device");
    assert_eq!(first_card.claims.allowed_devices.len(), 1);

    let profiles = membership_store
        .member_profiles(&initialized.workspace.workspace_id)
        .expect("copied registration profile");
    assert!(
        profiles[&first_card.claims.member_id]
            .answers
            .iter()
            .any(|answer| answer.field_id == CUSTOM_REGISTRATION_FIELD_ID
                && answer.value == "Test User")
    );
    let profile_policy_before: i64 = schema_client
        .query_one(
            "SELECT policy_generation FROM yichen_server.policy_state WHERE workspace_id = $1",
            &[&initialized.workspace.workspace_id],
        )
        .expect("policy generation before profile edit")
        .get(0);
    let profile_request = yichen_contracts::ServerMemberProfileSetRequest {
        member_id: first_card.claims.member_id.clone(),
        display_name: "Updated member".to_owned(),
        admin_note: "Administrator-only confidential note".to_owned(),
        answers: vec![ServerRegistrationAnswer {
            field_id: CUSTOM_REGISTRATION_FIELD_ID.to_owned(),
            value: "Edited profile value".to_owned(),
        }],
    };
    membership_store
        .set_member_profile(&initialized.workspace.workspace_id, &profile_request, 9_100)
        .expect("edit member profile");
    let reopened_profiles = PostgresMembershipStore::new(
        catalog
            .connect(&target)
            .expect("reopen member profile store"),
    )
    .member_profiles(&initialized.workspace.workspace_id)
    .expect("fresh connection persisted profiles");
    assert_eq!(
        reopened_profiles[&first_card.claims.member_id].admin_note,
        profile_request.admin_note
    );
    assert!(
        reopened_profiles[&first_card.claims.member_id]
            .answers
            .iter()
            .any(|answer| answer.field_id == CUSTOM_REGISTRATION_FIELD_ID
                && answer.value == "Edited profile value")
    );
    let signed_answer: String = schema_client.query_one(
        "SELECT answer_text FROM yichen_server.registration_application_answers WHERE application_id = $1 AND field_id = $2",
        &[&first_application_id, &CUSTOM_REGISTRATION_FIELD_ID],
    ).expect("original signed registration answer").get(0);
    assert_eq!(
        signed_answer, "Test User",
        "signed registration evidence must not be rewritten"
    );
    let profile_policy_after: i64 = schema_client
        .query_one(
            "SELECT policy_generation FROM yichen_server.policy_state WHERE workspace_id = $1",
            &[&initialized.workspace.workspace_id],
        )
        .expect("policy generation after profile edit")
        .get(0);
    assert_eq!(
        profile_policy_before, profile_policy_after,
        "display edits must not expire sessions"
    );
    let owner_edit = yichen_contracts::ServerMemberProfileSetRequest {
        member_id: repaired_owner.member_id.clone(),
        display_name: "Custom owner".to_owned(),
        admin_note: "Owner administration note".to_owned(),
        answers: Vec::new(),
    };
    membership_store
        .set_member_profile(&initialized.workspace.workspace_id, &owner_edit, 9_100)
        .expect("owner profile needs no registration application");
    assert_eq!(
        membership_store
            .ensure_owner_principal(&initialized.workspace.workspace_id, 9_110)
            .expect("owner profile preserved after repair")
            .display_name,
        "Custom owner"
    );
    let invalid_profile = yichen_contracts::ServerMemberProfileSetRequest {
        answers: vec![ServerRegistrationAnswer {
            field_id: "not_in_form".to_owned(),
            value: "invalid".to_owned(),
        }],
        ..profile_request.clone()
    };
    assert!(
        membership_store
            .set_member_profile(&initialized.workspace.workspace_id, &invalid_profile, 9_120)
            .is_err()
    );
    // The remainder of this broad integration fixture expects its original display names.
    membership_store
        .set_member_profile(
            &initialized.workspace.workspace_id,
            &yichen_contracts::ServerMemberProfileSetRequest {
                display_name: member_identity.identity().display_name().to_owned(),
                ..profile_request
            },
            9_130,
        )
        .expect("restore member display name");
    membership_store
        .set_member_profile(
            &initialized.workspace.workspace_id,
            &yichen_contracts::ServerMemberProfileSetRequest {
                display_name: repaired_owner.display_name.clone(),
                ..owner_edit
            },
            9_130,
        )
        .expect("restore owner display name");

    let second_application = registration_application(
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &member_identity,
        &second_member_device,
        registration_policy.revision,
        "22".repeat(16),
        10_000..200_000,
    );
    let second_submission = registration_gateway
        .submit(
            "integration-second-device",
            &entry_secret,
            &second_application,
            10_100,
        )
        .expect("second registration submission");
    let second_card = membership_service
        .approve(&ServerMemberReviewRequest {
            application_id: second_submission
                .application_id
                .expect("second application id"),
            reviewer_person_id: unlocked.identity().person_id().as_str().to_owned(),
            reviewer_device_id: device.license().device_id().as_str().to_owned(),
            approve: true,
            primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.to_owned(),
            group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.to_owned()],
            decided_at_unix_ms: 11_000,
            member_card_expires_at_unix_ms: 10_000_000,
        })
        .expect("approve second device");
    assert_eq!(second_card.claims.member_id, first_card.claims.member_id);
    assert_eq!(second_card.claims.allowed_devices.len(), 2);
    assert!(
        membership_store
            .member_profiles(&initialized.workspace.workspace_id)
            .expect("profiles after second device approval")[&second_card.claims.member_id]
            .answers
            .iter()
            .any(|answer| answer.field_id == CUSTOM_REGISTRATION_FIELD_ID
                && answer.value == "Edited profile value"),
        "approving another device must not overwrite administrator edits"
    );
    assert!(
        second_card
            .claims
            .allowed_devices
            .iter()
            .any(|claim| { claim.device_id == first_member_device.license().device_id().as_str() })
    );
    assert!(
        second_card.claims.allowed_devices.iter().any(|claim| {
            claim.device_id == second_member_device.license().device_id().as_str()
        })
    );

    let hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT,
        trace: TraceContext::root("33".repeat(16), "44".repeat(8)).expect("trace"),
        handshake_id: "55".repeat(16),
        target_workspace_id: initialized.workspace.workspace_id.clone(),
        person_id: member_identity.identity().person_id().as_str().to_owned(),
        device_id: second_member_device
            .license()
            .device_id()
            .as_str()
            .to_owned(),
        intent: RemoteHandshakeIntent::MemberAuthentication,
        requested_capabilities: vec!["workspace.page.read".to_owned()],
        client_nonce: "66".repeat(32),
        client_time_unix_ms: 12_000,
    };
    let mut challenges = RemoteChallengeService::new();
    let challenge = challenges
        .issue(
            &hello,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            12_100,
            30_000,
        )
        .expect("challenge");
    let proof = create_device_challenge_proof(&hello, &challenge, &second_member_device, 12_200)
        .expect("challenge proof");
    let session_store =
        PostgresSessionStore::new(catalog.connect(&target).expect("session connection"));
    let session = {
        let mut session_service = ServerSessionService::new(&session_store, &mut challenges);
        let session = session_service
            .establish(
                &hello,
                &challenge,
                &proof,
                second_member_device.license(),
                &second_card,
                12_200,
            )
            .expect("short session");
        assert_eq!(session.member_id, first_card.claims.member_id);
        session_service
            .record_successful_interaction(&session.session_id, 13_000)
            .expect("business interaction");
        session
    };
    session_store
        .install_session_capabilities(
            &session.session_id,
            &["workspace.page.read".to_owned()],
            12_300,
        )
        .expect("install token capabilities");
    session_store
        .install_session_capabilities(
            &session.session_id,
            &["workspace.page.read".to_owned()],
            12_400,
        )
        .expect("installing the same token scope is idempotent");
    assert_eq!(
        session_store
            .install_session_capabilities(
                &session.session_id,
                &["forum.write".to_owned(), "workspace.page.read".to_owned()],
                12_500,
            )
            .expect_err("an existing token scope cannot drift")
            .kind(),
        ServerSessionErrorKind::BindingMismatch
    );
    assert!(
        session_store
            .session_has_capability(&session.session_id, "workspace.page.read", 12_600)
            .expect("read installed token scope")
    );
    assert!(
        !session_store
            .session_has_capability(&session.session_id, "forum.write", 12_600)
            .expect("rejected capability was not installed")
    );

    let conversation =
        PostgresConversationStore::new(catalog.connect(&target).expect("conversation connection"));
    let member_conversation_session = ServerConversationSessionRequest {
        workspace_id: session.workspace_id.clone(),
        session_id: session.session_id.clone(),
        member_id: session.member_id.clone(),
        session_policy_generation: session.policy_generation,
    };
    let current_owner_session = owner_sessions
        .establish_owner_local(
            &initialized.workspace.workspace_id,
            &initialized.owner.person_id,
            &initialized.owner.device_id,
            12_650,
        )
        .expect("refresh owner conversation session");
    let owner_conversation_session = ServerConversationSessionRequest {
        workspace_id: current_owner_session.workspace_id.clone(),
        session_id: current_owner_session.session_id.clone(),
        member_id: current_owner_session.member_id.clone(),
        session_policy_generation: current_owner_session.policy_generation,
    };
    let conversation_page_store = PostgresServerWorkspacePageStore::new(
        catalog
            .connect(&target)
            .expect("conversation page connection"),
    );
    let member_conversation_page = conversation_page_store
        .page_for_session(&ServerWorkspacePageRequest {
            workspace_id: session.workspace_id.clone(),
            session_id: session.session_id.clone(),
            member_id: session.member_id.clone(),
            session_policy_generation: session.policy_generation,
        })
        .expect("member conversation page");
    assert!(member_conversation_page.fixed_modules.iter().any(|module| {
        module.module_id == "server.conversation"
            && module.kind == yichen_contracts::WorkspaceFixedModuleKind::Conversation
    }));
    assert_eq!(
        conversation_page_store
            .set_content_enabled(
                &initialized.workspace.workspace_id,
                "server.conversation",
                false,
                12_675,
            )
            .expect_err("the fixed member conversation cannot be owner-disabled")
            .kind(),
        ServerWorkspacePageErrorKind::InvalidInput
    );
    let pixel_room =
        PostgresPixelRoomStore::new(catalog.connect(&target).expect("pixel room connection"));
    let member_pixel_session = ServerPixelRoomSessionRequest {
        workspace_id: session.workspace_id.clone(),
        session_id: session.session_id.clone(),
        member_id: session.member_id.clone(),
        session_policy_generation: session.policy_generation,
    };
    let owner_pixel_session = ServerPixelRoomSessionRequest {
        workspace_id: current_owner_session.workspace_id.clone(),
        session_id: current_owner_session.session_id.clone(),
        member_id: current_owner_session.member_id.clone(),
        session_policy_generation: current_owner_session.policy_generation,
    };
    assert_eq!(
        schema_client
            .query_one(
                "SELECT count(*) FROM yichen_server.pixel_room_documents WHERE workspace_id=$1",
                &[&owner_pixel_session.workspace_id]
            )
            .expect("formal server initialization leaves no retired document")
            .get::<_, i64>(0),
        0
    );
    // Isolated fixtures retain coverage for the asset/publisher foundations still shared with the formal room.
    schema_client
        .execute(
            "INSERT INTO yichen_server.pixel_room_documents (
                    workspace_id, schema_version, revision, document_json,
                    updated_by_member_id, updated_at_unix_ms
                 ) VALUES (
                    $1, 1, 1,
                    jsonb_build_object(
                        'schema_version', 1, 'name', 'Pixel room',
                        'style_pack_id', 'common', 'columns', 20, 'rows', 14,
                        'tiles', (
                            SELECT jsonb_agg(jsonb_build_object(
                                'tile_id', 'common.wood_floor',
                                'passable_override', NULL
                            ) ORDER BY cell)
                            FROM generate_series(1, 280) AS cell
                        ),
                        'furniture', jsonb_build_array(
                            jsonb_build_object('instance_id', 'room-bookshelf',
                                'template_id', 'common.bookshelf',
                                'position', jsonb_build_object('column', 3, 'row', 3),
                                'rotation', 0, 'passable_override', NULL,
                                'actions', jsonb_build_array()),
                            jsonb_build_object('instance_id', 'room-writing-desk',
                                'template_id', 'common.writing_desk',
                                'position', jsonb_build_object('column', 7, 'row', 3),
                                'rotation', 0, 'passable_override', NULL,
                                'actions', jsonb_build_array()),
                            jsonb_build_object('instance_id', 'room-sofa',
                                'template_id', 'common.sofa',
                                'position', jsonb_build_object('column', 13, 'row', 6),
                                'rotation', 0, 'passable_override', NULL,
                                'actions', jsonb_build_array()),
                            jsonb_build_object('instance_id', 'room-tea-table',
                                'template_id', 'common.tea_table',
                                'position', jsonb_build_object('column', 9, 'row', 7),
                                'rotation', 0, 'passable_override', NULL,
                                'actions', jsonb_build_array())
                        )
                    )::text,
                    $1, $2
                 )",
            &[&owner_pixel_session.workspace_id, &12_100_i64],
        )
        .expect("isolated backend fixture");
    for (instance_id, template_id, column_index, row_index) in [
        ("room-bookshelf", "common.bookshelf", 3_i16, 3_i16),
        ("room-writing-desk", "common.writing_desk", 7_i16, 3_i16),
        ("room-sofa", "common.sofa", 13_i16, 6_i16),
        ("room-tea-table", "common.tea_table", 9_i16, 7_i16),
    ] {
        schema_client
            .execute(
                "INSERT INTO yichen_server.pixel_room_furniture_instances (
                        workspace_id, instance_id, template_id, document_revision,
                        column_index, row_index, rotation
                     ) VALUES ($1, $2, $3, 1, $4, $5, 0)",
                &[
                    &owner_pixel_session.workspace_id,
                    &instance_id,
                    &template_id,
                    &column_index,
                    &row_index,
                ],
            )
            .expect("isolated backend fixture");
    }
    let initial_room = pixel_room
        .document(&ServerPixelRoomDocumentGetRequest {
            session: member_pixel_session.clone(),
            now_unix_ms: 12_676,
        })
        .expect("member reads server room");
    assert_eq!(initial_room.document_record.revision, 1);
    assert!(
        initial_room
            .document_record
            .document
            .furniture
            .iter()
            .all(|placement| !placement.instance_id.is_empty())
    );
    // Probe untouched server bootstrap before continuing the released v1 scenarios.
    let read_fresh = |room_session: &ServerPixelRoomSessionRequest| {
        let mut fresh_json = String::new();
        let mut fresh_offset = 0;
        let mut fresh_revision = None;
        let mut fresh_source_revision = None;
        loop {
            let range = pixel_room
                .world_read_range(&ServerPixelRoomWorldReadRequest {
                    session: room_session.clone(),
                    channel: ServerPixelRoomWorldChannel::Published,
                    byte_offset: fresh_offset,
                    max_bytes: 32768,
                    expected_revision: fresh_revision,
                    expected_source_revision: fresh_source_revision,
                    now_unix_ms: 12_676,
                })
                .expect("fresh server world bootstrap");
            assert_eq!(range.current_member_id, room_session.member_id);
            fresh_revision = Some(range.revision);
            fresh_source_revision = Some(range.source_revision);
            fresh_json.push_str(&range.fragment);
            match range.next_byte_offset {
                Some(next) => fresh_offset = next,
                None => break,
            }
        }
        (
            serde_json::from_str::<serde_json::Value>(&fresh_json).expect("fresh server world"),
            fresh_revision.expect("revision"),
        )
    };
    let (fresh, fresh_revision) = read_fresh(&member_pixel_session);
    let preset: serde_json::Value = serde_json::from_str(include_str!(
        "../../../apps/yichen-desktop-ui/src/modules/pixel-room/world-template.json"
    ))
    .expect("curated preset");
    assert_eq!(fresh_revision, 0);
    assert_eq!(fresh["maps"][0]["columns"], preset["maps"][0]["columns"]);
    assert_eq!(fresh["maps"][0]["entry"], preset["maps"][0]["entry"]);
    assert_eq!(
        fresh["maps"][0]["furniture"],
        preset["maps"][0]["furniture"]
    );
    let yard_doors = |world: &serde_json::Value| {
        world["maps"][0]["portals"]
            .as_array()
            .expect("home portals")
            .iter()
            .filter(|portal| portal["targetMapId"] == "yard")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(yard_doors(&fresh), yard_doors(&preset));
    assert_eq!(
        fresh["maps"][0]["portals"],
        serde_json::json!(yard_doors(&preset))
    );
    assert_eq!(fresh["maps"][1]["portals"], preset["maps"][1]["portals"]);
    for private in fresh["maps"].as_array().expect("maps").iter().skip(2) {
        assert_eq!(private["entry"], preset["maps"][2]["entry"]);
        assert_eq!(private["columns"], preset["maps"][2]["columns"]);
        assert_eq!(private["rows"], preset["maps"][2]["rows"]);
        assert_eq!(private["portals"], serde_json::json!([]));
    }
    let fresh_presence = pixel_room
        .world_presences(&ServerPixelRoomPresenceListRequest {
            session: member_pixel_session.clone(),
            now_unix_ms: 12_676,
        })
        .expect("fresh server presence uses preset entries");
    assert_eq!(fresh_presence.server_now_unix_ms, Some(12_676));
    let member_projection = fresh_presence
        .actors
        .iter()
        .find(|actor| actor.member_id.as_deref() == Some(member_pixel_session.member_id.as_str()))
        .expect("fresh member projection");
    assert_eq!(
        member_projection.position.column as u64,
        preset["maps"][2]["entry"]["column"]
            .as_u64()
            .expect("entry column")
    );
    assert_eq!(
        member_projection.position.row as u64,
        preset["maps"][2]["entry"]["row"]
            .as_u64()
            .expect("entry row")
    );

    // Existing hand-authored portals survive when a later member needs a room,
    // even if the public home has only one standable tile and no portal slot.
    let mut awaiting_member = fresh.clone();
    awaiting_member["maps"]
        .as_array_mut()
        .expect("maps")
        .retain(|map| map["ownership"]["ownerId"] != member_pixel_session.member_id);
    awaiting_member["avatars"]
        .as_array_mut()
        .expect("avatars")
        .retain(|avatar| avatar["ownerId"] != member_pixel_session.member_id);
    let foreign_room = awaiting_member["maps"]
        .as_array()
        .expect("maps")
        .iter()
        .find(|map| map["ownership"]["kind"] == "personal")
        .expect("another member's room")
        .clone();
    let home_entry = awaiting_member["maps"][0]["entry"].clone();
    let columns = awaiting_member["maps"][0]["columns"]
        .as_u64()
        .expect("columns");
    let entry_index = home_entry["row"].as_u64().expect("row") * columns
        + home_entry["column"].as_u64().expect("column");
    for (index, tile) in awaiting_member["maps"][0]["tiles"]
        .as_array_mut()
        .expect("tiles")
        .iter_mut()
        .enumerate()
    {
        tile["walkableOverride"] = serde_json::json!(index as u64 == entry_index);
    }
    awaiting_member["maps"][0]["furniture"] = serde_json::json!([]);
    awaiting_member["maps"][0]["portals"] = serde_json::json!([]);
    for portal in awaiting_member["maps"][1]["portals"]
        .as_array_mut()
        .expect("yard portals")
    {
        portal["targetPosition"] = home_entry.clone();
    }
    let manual_portal = serde_json::json!({"id":"manual-private-door","position":awaiting_member["maps"][1]["entry"],"targetMapId":foreign_room["id"],"targetPosition":foreign_room["entry"],"label":"Manual connection","pairedPortalId":"future-return"});
    awaiting_member["maps"][1]["portals"]
        .as_array_mut()
        .expect("yard portals")
        .push(manual_portal);
    yichen_server::validate_pixel_room_world_document(&awaiting_member, true)
        .expect("one standable tile and an independent manual portal publish");
    assert_eq!(schema_client.execute("UPDATE yichen_server.pixel_room_world_documents SET world_json=$2 WHERE workspace_id=$1 AND scope_key='published' AND revision=0", &[&member_pixel_session.workspace_id, &serde_json::to_string(&awaiting_member).expect("waiting world")]).expect("isolated new-member fixture"), 1);
    let (synchronized, revision) = read_fresh(&owner_pixel_session);
    assert_eq!(revision, 1);
    assert_eq!(synchronized["maps"][0], awaiting_member["maps"][0]);
    assert_eq!(synchronized["maps"][1], awaiting_member["maps"][1]);
    let new_private = synchronized["maps"]
        .as_array()
        .expect("maps")
        .iter()
        .find(|map| map["ownership"]["ownerId"] == member_pixel_session.member_id)
        .expect("new member gets a list-accessible room");
    assert_eq!(new_private["portals"], serde_json::json!([]));
    assert_eq!(new_private["entry"], preset["maps"][2]["entry"]);
    yichen_server::validate_pixel_room_world_document(&synchronized, true)
        .expect("new room safe without adding a public portal");
    assert_eq!(
        read_fresh(&member_pixel_session).0["maps"],
        synchronized["maps"]
    );
    assert_eq!(
        schema_client
            .execute(
                "DELETE FROM yichen_server.pixel_room_world_documents WHERE workspace_id=$1 AND scope_key='published' AND revision=1",
                &[&member_pixel_session.workspace_id],
            )
            .expect("discard only the world generated and modified by this isolated test"),
        1
    );
    let member_content_idempotency = IdempotencyContext::new(
        "41".repeat(16),
        "42".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("member pixel content idempotency");
    let member_content_request = ServerPixelRoomContentUpsertRequest {
        session: member_pixel_session.clone(),
        mutation_id: member_content_idempotency.key.clone(),
        furniture_instance_id: "room-bookshelf".to_owned(),
        expected_revision: None,
        payload: ServerPixelRoomContentPayload::Text {
            text: "Member reading notes".to_owned(),
        },
        updated_at_unix_ms: 12_677,
    };
    let (member_content, origin) = pixel_room
        .upsert_content_idempotent(
            &member_content_request,
            &member_content_idempotency,
            86_412_677,
        )
        .expect("member uses furniture");
    assert_eq!(origin, IdempotencyResultOrigin::Executed);
    let (_, replay_origin) = pixel_room
        .upsert_content_idempotent(
            &member_content_request,
            &member_content_idempotency,
            86_412_677,
        )
        .expect("member furniture replay");
    assert_eq!(replay_origin, IdempotencyResultOrigin::Reused);

    let concurrent_content_barrier = Arc::new(Barrier::new(2));
    let concurrent_content_handles = [
        ("a0".repeat(16), "b0".repeat(32), "Concurrent note A"),
        ("a1".repeat(16), "b1".repeat(32), "Concurrent note B"),
    ]
    .into_iter()
    .map(|(key, fingerprint, text)| {
        let store = PostgresPixelRoomStore::new(
            catalog
                .connect(&target)
                .expect("concurrent content connection"),
        );
        let session = member_pixel_session.clone();
        let barrier = Arc::clone(&concurrent_content_barrier);
        thread::spawn(move || {
            let idempotency = IdempotencyContext::new(
                key,
                fingerprint,
                WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            )
            .expect("concurrent content idempotency");
            let request = ServerPixelRoomContentUpsertRequest {
                session,
                mutation_id: idempotency.key.clone(),
                furniture_instance_id: "room-sofa".to_owned(),
                expected_revision: None,
                payload: ServerPixelRoomContentPayload::Text {
                    text: text.to_owned(),
                },
                updated_at_unix_ms: 12_677,
            };
            barrier.wait();
            store.upsert_content_idempotent(&request, &idempotency, 86_412_677)
        })
    })
    .collect::<Vec<_>>();
    let concurrent_content_results = concurrent_content_handles
        .into_iter()
        .map(|handle| handle.join().expect("concurrent content thread"))
        .collect::<Vec<_>>();
    let successful_concurrent_content = concurrent_content_results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect::<Vec<_>>();
    assert_eq!(successful_concurrent_content.len(), 1);
    assert_eq!(
        concurrent_content_results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .filter(|error| error.kind() == ServerPixelRoomErrorKind::RevisionConflict)
            .count(),
        1
    );
    let stored_concurrent_content_id: String = schema_client
        .query_one(
            "SELECT content_id FROM yichen_server.pixel_room_furniture_contents
             WHERE workspace_id = $1 AND furniture_instance_id = 'room-sofa'
               AND owner_member_id = $2 AND slot_key = 'primary'",
            &[
                &initialized.workspace.workspace_id,
                &member_pixel_session.member_id,
            ],
        )
        .expect("one concurrent furniture content")
        .get(0);
    assert_eq!(
        stored_concurrent_content_id,
        successful_concurrent_content[0].0.content.content_id
    );

    let member_structure_idempotency = IdempotencyContext::new(
        "43".repeat(16),
        "44".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("member structure idempotency");
    assert_eq!(
        pixel_room
            .update_document_idempotent(
                &ServerPixelRoomDocumentUpdateRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: member_structure_idempotency.key.clone(),
                    expected_revision: initial_room.document_record.revision,
                    document: initial_room.document_record.document.clone(),
                    updated_at_unix_ms: 12_678,
                },
                &member_structure_idempotency,
                86_412_678,
            )
            .expect_err("ordinary member cannot edit room structure")
            .kind(),
        ServerPixelRoomErrorKind::StructureForbidden
    );

    let owner_content_idempotency = IdempotencyContext::new(
        "45".repeat(16),
        "46".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("owner pixel content idempotency");
    let (owner_content, _) = pixel_room
        .upsert_content_idempotent(
            &ServerPixelRoomContentUpsertRequest {
                session: owner_pixel_session.clone(),
                mutation_id: owner_content_idempotency.key.clone(),
                furniture_instance_id: "room-writing-desk".to_owned(),
                expected_revision: None,
                payload: ServerPixelRoomContentPayload::Text {
                    text: "Owner desk note".to_owned(),
                },
                updated_at_unix_ms: 12_679,
            },
            &owner_content_idempotency,
            86_412_679,
        )
        .expect("owner has an independent furniture slot");
    let member_delete_other_idempotency = IdempotencyContext::new(
        "47".repeat(16),
        "48".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("member delete other idempotency");
    assert_eq!(
        pixel_room
            .delete_content_idempotent(
                &ServerPixelRoomContentDeleteRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: member_delete_other_idempotency.key.clone(),
                    content_id: owner_content.content.content_id.clone(),
                    expected_revision: owner_content.content.revision,
                    updated_at_unix_ms: 12_680,
                },
                &member_delete_other_idempotency,
                86_412_680,
            )
            .expect_err("member cannot delete another member's content")
            .kind(),
        ServerPixelRoomErrorKind::ContentForbidden
    );

    let member_moderate_idempotency = IdempotencyContext::new(
        "49".repeat(16),
        "4a".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("member moderate idempotency");
    assert_eq!(
        pixel_room
            .moderate_content_idempotent(
                &ServerPixelRoomContentModerateRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: member_moderate_idempotency.key.clone(),
                    content_id: owner_content.content.content_id.clone(),
                    expected_revision: owner_content.content.revision,
                    state: ServerPixelRoomContentState::Removed,
                    reason: Some("not permitted".to_owned()),
                    updated_at_unix_ms: 12_681,
                },
                &member_moderate_idempotency,
                86_412_681,
            )
            .expect_err("member cannot moderate")
            .kind(),
        ServerPixelRoomErrorKind::ContentForbidden
    );

    let owner_structure_idempotency = IdempotencyContext::new(
        "4b".repeat(16),
        "4c".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("owner structure idempotency");
    let mut renamed_document = initial_room.document_record.document.clone();
    renamed_document.name = "Shared pixel room".to_owned();
    let (updated_room, _) = pixel_room
        .update_document_idempotent(
            &ServerPixelRoomDocumentUpdateRequest {
                session: owner_pixel_session.clone(),
                mutation_id: owner_structure_idempotency.key.clone(),
                expected_revision: initial_room.document_record.revision,
                document: renamed_document,
                updated_at_unix_ms: 12_682,
            },
            &owner_structure_idempotency,
            86_412_682,
        )
        .expect("core administrator edits structure");
    assert_eq!(updated_room.document.revision, 2);
    let snapshot = pixel_room
        .snapshot(&ServerPixelRoomSnapshotRequest {
            session: member_pixel_session.clone(),
            now_unix_ms: 12_683,
        })
        .expect("member reads shared room snapshot");
    assert_eq!(snapshot.document.document.name, "Shared pixel room");
    assert_eq!(snapshot.contents.len(), 3);
    let beichen_update = ServerPixelRoomBeichenPresenceUpdate {
        workspace_id: initialized.workspace.workspace_id.clone(),
        activity: ServerPixelRoomPresenceActivity::Status,
        status_text: "Working".to_owned(),
        updated_at_unix_ms: 12_684,
    };
    let projected = pixel_room
        .update_beichen_system_presence(&beichen_update)
        .expect("owner host projects local Beichen state");
    assert!(projected.changed);
    assert_eq!(projected.sequence, snapshot.sequence + 1);
    let unchanged = pixel_room
        .update_beichen_system_presence(&ServerPixelRoomBeichenPresenceUpdate {
            updated_at_unix_ms: 12_685,
            ..beichen_update
        })
        .expect("unchanged Beichen state is not rewritten");
    assert!(!unchanged.changed);
    assert_eq!(unchanged.sequence, projected.sequence);
    let projected_snapshot = pixel_room
        .snapshot(&ServerPixelRoomSnapshotRequest {
            session: member_pixel_session.clone(),
            now_unix_ms: 12_686,
        })
        .expect("member reads projected Beichen state");
    assert!(projected_snapshot.presences.iter().any(|presence| {
        presence.actor_id == "beichen"
            && presence.member_id.is_none()
            && presence.activity == ServerPixelRoomPresenceActivity::Status
            && presence.status_text == "Working"
    }));

    let owner_moderate_idempotency = IdempotencyContext::new(
        "4d".repeat(16),
        "4e".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("owner moderate idempotency");
    let (moderated, _) = pixel_room
        .moderate_content_idempotent(
            &ServerPixelRoomContentModerateRequest {
                session: owner_pixel_session.clone(),
                mutation_id: owner_moderate_idempotency.key.clone(),
                content_id: member_content.content.content_id.clone(),
                expected_revision: member_content.content.revision,
                state: ServerPixelRoomContentState::Removed,
                reason: Some("owner moderation".to_owned()),
                updated_at_unix_ms: 12_684,
            },
            &owner_moderate_idempotency,
            86_412_684,
        )
        .expect("core administrator moderates member content");
    assert_eq!(
        moderated.content.state,
        ServerPixelRoomContentState::Removed
    );

    let mut image_bytes = vec![0_u8; 55 * 1024];
    image_bytes[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    for (index, byte) in image_bytes.iter_mut().enumerate().skip(8) {
        *byte = u8::try_from(index % 251).expect("bounded image fixture byte");
    }
    let image_sha256 = hex(&Sha256::digest(&image_bytes));
    let upload_begin_idempotency = IdempotencyContext::new(
        "51".repeat(16),
        "52".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("asset begin idempotency");
    let upload_begin_request = ServerPixelRoomAssetUploadBeginRequest {
        session: member_pixel_session.clone(),
        mutation_id: upload_begin_idempotency.key.clone(),
        purpose: ServerPixelRoomAssetPurpose::Content,
        asset_kind: ServerPixelRoomAssetKind::Image,
        mime_type: "image/png".to_owned(),
        display_name: "Shared plan.png".to_owned(),
        byte_length: u64::try_from(image_bytes.len()).expect("fixture length"),
        sha256: image_sha256,
        updated_at_unix_ms: 12_685,
    };
    let (upload, upload_origin) = pixel_room
        .begin_asset_upload_idempotent(&upload_begin_request, &upload_begin_idempotency, 86_412_685)
        .expect("member starts a bounded content asset upload");
    assert_eq!(upload_origin, IdempotencyResultOrigin::Executed);
    assert_eq!(upload.asset.state, ServerPixelRoomAssetState::Pending);
    let (_, upload_replay_origin) = pixel_room
        .begin_asset_upload_idempotent(&upload_begin_request, &upload_begin_idempotency, 86_412_685)
        .expect("asset begin replay");
    assert_eq!(upload_replay_origin, IdempotencyResultOrigin::Reused);

    let first_chunk_length = yichen_contracts::SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES;
    for (chunk_index, (chunk, key, fingerprint, updated_at)) in [
        (
            &image_bytes[..first_chunk_length],
            "53".repeat(16),
            "54".repeat(32),
            12_686,
        ),
        (
            &image_bytes[first_chunk_length..],
            "55".repeat(16),
            "56".repeat(32),
            12_687,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let idempotency =
            IdempotencyContext::new(key, fingerprint, WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION)
                .expect("asset chunk idempotency");
        let byte_offset = if chunk_index == 0 {
            0
        } else {
            u64::try_from(first_chunk_length).expect("chunk offset")
        };
        let (progress, origin) = pixel_room
            .append_asset_chunk_idempotent(
                &ServerPixelRoomAssetUploadChunkRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: idempotency.key.clone(),
                    upload_id: upload.upload_id.clone(),
                    chunk_index: u32::try_from(chunk_index).expect("chunk index"),
                    byte_offset,
                    chunk_base64: Base64UrlUnpadded::encode_string(chunk),
                    chunk_sha256: hex(&Sha256::digest(chunk)),
                    updated_at_unix_ms: updated_at,
                },
                &idempotency,
                86_412_687,
            )
            .expect("append an ordered asset chunk");
        assert_eq!(origin, IdempotencyResultOrigin::Executed);
        assert_eq!(
            progress.received_byte_length,
            byte_offset + chunk.len() as u64
        );
    }

    let commit_idempotency = IdempotencyContext::new(
        "57".repeat(16),
        "58".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("asset commit idempotency");
    let (ready_asset, commit_origin) = pixel_room
        .commit_asset_upload_idempotent(
            &ServerPixelRoomAssetUploadCommitRequest {
                session: member_pixel_session.clone(),
                mutation_id: commit_idempotency.key.clone(),
                upload_id: upload.upload_id.clone(),
                updated_at_unix_ms: 12_688,
            },
            &commit_idempotency,
            86_412_688,
        )
        .expect("commit a complete integrity-checked asset");
    assert_eq!(commit_origin, IdempotencyResultOrigin::Executed);
    assert_eq!(ready_asset.state, ServerPixelRoomAssetState::Ready);
    assert_eq!(
        pixel_room
            .describe_asset(&ServerPixelRoomAssetDescribeRequest {
                session: member_pixel_session.clone(),
                asset_id: ready_asset.asset_id.clone(),
                now_unix_ms: 12_689,
            })
            .expect("owner describes ready asset"),
        ready_asset
    );
    let range = pixel_room
        .read_asset_range(&ServerPixelRoomAssetReadRangeRequest {
            session: member_pixel_session.clone(),
            asset_id: ready_asset.asset_id.clone(),
            byte_offset: 0,
            max_bytes: yichen_contracts::SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES,
            now_unix_ms: 12_690,
        })
        .expect("read a bounded range spanning stored chunks");
    assert!(range.eof);
    assert_eq!(
        Base64UrlUnpadded::decode_vec(&range.bytes_base64).expect("asset range base64"),
        image_bytes
    );

    let image_content_idempotency = IdempotencyContext::new(
        "59".repeat(16),
        "5a".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("image content idempotency");
    let (image_content, _) = pixel_room
        .upsert_content_idempotent(
            &ServerPixelRoomContentUpsertRequest {
                session: member_pixel_session.clone(),
                mutation_id: image_content_idempotency.key.clone(),
                furniture_instance_id: "room-writing-desk".to_owned(),
                expected_revision: None,
                payload: ServerPixelRoomContentPayload::Image {
                    asset_id: ready_asset.asset_id.clone(),
                    display_name: ready_asset.display_name.clone(),
                },
                updated_at_unix_ms: 12_691,
            },
            &image_content_idempotency,
            86_412_691,
        )
        .expect("member attaches their ready asset to furniture");
    let delete_in_use_idempotency = IdempotencyContext::new(
        "5b".repeat(16),
        "5c".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("asset delete in-use idempotency");
    assert_eq!(
        pixel_room
            .delete_asset_idempotent(
                &ServerPixelRoomAssetDeleteRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: delete_in_use_idempotency.key.clone(),
                    asset_id: ready_asset.asset_id.clone(),
                    updated_at_unix_ms: 12_692,
                },
                &delete_in_use_idempotency,
                86_412_692,
            )
            .expect_err("visible furniture content keeps its asset alive")
            .kind(),
        ServerPixelRoomErrorKind::AssetInUse
    );
    let image_content_delete_idempotency = IdempotencyContext::new(
        "5d".repeat(16),
        "5e".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("image content delete idempotency");
    let (deleted_image_content, _) = pixel_room
        .delete_content_idempotent(
            &ServerPixelRoomContentDeleteRequest {
                session: member_pixel_session.clone(),
                mutation_id: image_content_delete_idempotency.key.clone(),
                content_id: image_content.content.content_id,
                expected_revision: image_content.content.revision,
                updated_at_unix_ms: 12_693,
            },
            &image_content_delete_idempotency,
            86_412_693,
        )
        .expect("remove furniture content before deleting its asset");
    let concurrent_asset_barrier = Arc::new(Barrier::new(2));
    let content_store = PostgresPixelRoomStore::new(
        catalog
            .connect(&target)
            .expect("concurrent asset content connection"),
    );
    let content_session = member_pixel_session.clone();
    let content_asset_id = ready_asset.asset_id.clone();
    let content_asset_name = ready_asset.display_name.clone();
    let content_barrier = Arc::clone(&concurrent_asset_barrier);
    let content_revision = deleted_image_content.content.revision;
    let content_handle = thread::spawn(move || {
        let idempotency = IdempotencyContext::new(
            "80".repeat(16),
            "81".repeat(32),
            WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
        )
        .expect("concurrent asset content idempotency");
        let request = ServerPixelRoomContentUpsertRequest {
            session: content_session,
            mutation_id: idempotency.key.clone(),
            furniture_instance_id: "room-writing-desk".to_owned(),
            expected_revision: Some(content_revision),
            payload: ServerPixelRoomContentPayload::Image {
                asset_id: content_asset_id,
                display_name: content_asset_name,
            },
            updated_at_unix_ms: 12_694,
        };
        content_barrier.wait();
        content_store.upsert_content_idempotent(&request, &idempotency, 86_412_694)
    });
    let delete_store = PostgresPixelRoomStore::new(
        catalog
            .connect(&target)
            .expect("concurrent asset delete connection"),
    );
    let delete_session = member_pixel_session.clone();
    let delete_asset_id = ready_asset.asset_id.clone();
    let delete_barrier = Arc::clone(&concurrent_asset_barrier);
    let delete_handle = thread::spawn(move || {
        let idempotency = IdempotencyContext::new(
            "82".repeat(16),
            "83".repeat(32),
            WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
        )
        .expect("concurrent asset delete idempotency");
        let request = ServerPixelRoomAssetDeleteRequest {
            session: delete_session,
            mutation_id: idempotency.key.clone(),
            asset_id: delete_asset_id,
            updated_at_unix_ms: 12_694,
        };
        delete_barrier.wait();
        delete_store.delete_asset_idempotent(&request, &idempotency, 86_412_694)
    });
    let concurrent_content = content_handle.join().expect("concurrent content thread");
    let concurrent_delete = delete_handle.join().expect("concurrent delete thread");
    match (concurrent_content, concurrent_delete) {
        (Ok((attached, _)), Err(error)) => {
            assert_eq!(error.kind(), ServerPixelRoomErrorKind::AssetInUse);
            let cleanup_content_idempotency = IdempotencyContext::new(
                "84".repeat(16),
                "85".repeat(32),
                WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
            )
            .expect("concurrent content cleanup idempotency");
            pixel_room
                .delete_content_idempotent(
                    &ServerPixelRoomContentDeleteRequest {
                        session: member_pixel_session.clone(),
                        mutation_id: cleanup_content_idempotency.key.clone(),
                        content_id: attached.content.content_id,
                        expected_revision: attached.content.revision,
                        updated_at_unix_ms: 12_695,
                    },
                    &cleanup_content_idempotency,
                    86_412_695,
                )
                .expect("remove the winning concurrent content");
            let cleanup_asset_idempotency = IdempotencyContext::new(
                "86".repeat(16),
                "87".repeat(32),
                WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
            )
            .expect("concurrent asset cleanup idempotency");
            pixel_room
                .delete_asset_idempotent(
                    &ServerPixelRoomAssetDeleteRequest {
                        session: member_pixel_session.clone(),
                        mutation_id: cleanup_asset_idempotency.key.clone(),
                        asset_id: ready_asset.asset_id.clone(),
                        updated_at_unix_ms: 12_696,
                    },
                    &cleanup_asset_idempotency,
                    86_412_696,
                )
                .expect("delete asset after concurrent content cleanup");
        }
        (Err(error), Ok((removed, _))) => {
            assert_eq!(error.kind(), ServerPixelRoomErrorKind::AssetNotFound);
            assert_eq!(removed.state, ServerPixelRoomAssetState::Removed);
        }
        (content, deletion) => panic!(
            "asset reference and deletion must serialize, got content={content:?}, deletion={deletion:?}"
        ),
    }
    let asset_state: String = schema_client
        .query_one(
            "SELECT state FROM yichen_server.pixel_room_assets
             WHERE workspace_id = $1 AND asset_id = $2",
            &[&initialized.workspace.workspace_id, &ready_asset.asset_id],
        )
        .expect("serialized asset state")
        .get(0);
    let visible_reference: bool = schema_client
        .query_one(
            "SELECT EXISTS (
                SELECT 1 FROM yichen_server.pixel_room_furniture_contents
                WHERE workspace_id = $1 AND state = 'visible'
                  AND payload_json::jsonb ->> 'asset_id' = $2
             )",
            &[&initialized.workspace.workspace_id, &ready_asset.asset_id],
        )
        .expect("serialized asset references")
        .get(0);
    assert_eq!(asset_state, "removed");
    assert!(!visible_reference);

    let abort_bytes = b"abort this upload";
    let abort_begin_idempotency = IdempotencyContext::new(
        "61".repeat(16),
        "62".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("abort begin idempotency");
    let (abort_upload, _) = pixel_room
        .begin_asset_upload_idempotent(
            &ServerPixelRoomAssetUploadBeginRequest {
                session: member_pixel_session.clone(),
                mutation_id: abort_begin_idempotency.key.clone(),
                purpose: ServerPixelRoomAssetPurpose::Content,
                asset_kind: ServerPixelRoomAssetKind::Audio,
                mime_type: "audio/mpeg".to_owned(),
                display_name: "unfinished.mp3".to_owned(),
                byte_length: abort_bytes.len() as u64,
                sha256: hex(&Sha256::digest(abort_bytes)),
                updated_at_unix_ms: 12_695,
            },
            &abort_begin_idempotency,
            86_412_695,
        )
        .expect("start an upload that will be aborted");
    let abort_idempotency = IdempotencyContext::new(
        "63".repeat(16),
        "64".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("asset abort idempotency");
    pixel_room
        .abort_asset_upload_idempotent(
            &ServerPixelRoomAssetUploadAbortRequest {
                session: member_pixel_session.clone(),
                mutation_id: abort_idempotency.key.clone(),
                upload_id: abort_upload.upload_id,
                updated_at_unix_ms: 12_696,
            },
            &abort_idempotency,
            86_412_696,
        )
        .expect("abort an open upload");
    assert_eq!(
        pixel_room
            .describe_asset(&ServerPixelRoomAssetDescribeRequest {
                session: member_pixel_session.clone(),
                asset_id: abort_upload.asset.asset_id,
                now_unix_ms: 12_697,
            })
            .expect_err("aborted assets are no longer readable")
            .kind(),
        ServerPixelRoomErrorKind::AssetNotFound
    );

    let material_begin_idempotency = IdempotencyContext::new(
        "65".repeat(16),
        "66".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("material begin idempotency");
    let material_upload = pixel_room
        .begin_asset_upload_idempotent(
            &ServerPixelRoomAssetUploadBeginRequest {
                session: member_pixel_session.clone(),
                mutation_id: material_begin_idempotency.key.clone(),
                purpose: ServerPixelRoomAssetPurpose::Material,
                asset_kind: ServerPixelRoomAssetKind::Image,
                mime_type: "image/png".to_owned(),
                display_name: "room material.png".to_owned(),
                byte_length: 1,
                sha256: hex(&Sha256::digest([0_u8])),
                updated_at_unix_ms: 12_698,
            },
            &material_begin_idempotency,
            86_412_698,
        )
        .expect("members upload materials for their own room")
        .0;
    assert_eq!(
        material_upload.asset.purpose,
        ServerPixelRoomAssetPurpose::Material
    );
    assert_eq!(
        material_upload.asset.owner_member_id,
        member_pixel_session.member_id
    );
    let material_abort = IdempotencyContext::new(
        "67".repeat(16),
        "68".repeat(32),
        WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
    )
    .expect("material abort idempotency");
    pixel_room
        .abort_asset_upload_idempotent(
            &ServerPixelRoomAssetUploadAbortRequest {
                session: member_pixel_session.clone(),
                mutation_id: material_abort.key.clone(),
                upload_id: material_upload.upload_id,
                updated_at_unix_ms: 12_698,
            },
            &material_abort,
            86_412_698,
        )
        .expect("release material upload before independent quota fixture");

    for seed in 0_u8..7 {
        let idempotency = IdempotencyContext::new(
            format!("{:02x}", 0xc0_u8 + seed).repeat(16),
            format!("{:02x}", 0xd0_u8 + seed).repeat(32),
            WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
        )
        .expect("quota fixture idempotency");
        pixel_room
            .begin_asset_upload_idempotent(
                &ServerPixelRoomAssetUploadBeginRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: idempotency.key.clone(),
                    purpose: ServerPixelRoomAssetPurpose::Content,
                    asset_kind: ServerPixelRoomAssetKind::Image,
                    mime_type: "image/png".to_owned(),
                    display_name: format!("quota-{seed}.png"),
                    byte_length: 1,
                    sha256: hex(&Sha256::digest([seed])),
                    updated_at_unix_ms: 12_699,
                },
                &idempotency,
                86_412_699,
            )
            .expect("reserve one of seven upload quota slots");
    }
    let concurrent_quota_barrier = Arc::new(Barrier::new(2));
    let concurrent_quota_handles = [
        ("e0".repeat(16), "f0".repeat(32), "quota-race-a.png"),
        ("e1".repeat(16), "f1".repeat(32), "quota-race-b.png"),
    ]
    .into_iter()
    .map(|(key, fingerprint, display_name)| {
        let store = PostgresPixelRoomStore::new(
            catalog
                .connect(&target)
                .expect("concurrent quota connection"),
        );
        let session = member_pixel_session.clone();
        let barrier = Arc::clone(&concurrent_quota_barrier);
        thread::spawn(move || {
            let idempotency = IdempotencyContext::new(
                key,
                fingerprint,
                WORKSPACE_REMOTE_RESOURCE_INVOKE_OPERATION,
            )
            .expect("concurrent quota idempotency");
            let request = ServerPixelRoomAssetUploadBeginRequest {
                session,
                mutation_id: idempotency.key.clone(),
                purpose: ServerPixelRoomAssetPurpose::Content,
                asset_kind: ServerPixelRoomAssetKind::Image,
                mime_type: "image/png".to_owned(),
                display_name: display_name.to_owned(),
                byte_length: 1,
                sha256: hex(&Sha256::digest([0xff])),
                updated_at_unix_ms: 12_699,
            };
            barrier.wait();
            store.begin_asset_upload_idempotent(&request, &idempotency, 86_412_699)
        })
    })
    .collect::<Vec<_>>();
    let concurrent_quota_results = concurrent_quota_handles
        .into_iter()
        .map(|handle| handle.join().expect("concurrent quota thread"))
        .collect::<Vec<_>>();
    assert_eq!(
        concurrent_quota_results
            .iter()
            .filter(|result| result.is_ok())
            .count(),
        1
    );
    assert_eq!(
        concurrent_quota_results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .filter(|error| error.kind() == ServerPixelRoomErrorKind::AssetQuotaExceeded)
            .count(),
        1
    );
    let open_upload_count: i64 = schema_client
        .query_one(
            "SELECT count(*) FROM yichen_server.pixel_room_asset_uploads
             WHERE workspace_id = $1 AND owner_member_id = $2 AND state = 'open'",
            &[
                &initialized.workspace.workspace_id,
                &member_pixel_session.member_id,
            ],
        )
        .expect("bounded open upload count")
        .get(0);
    assert_eq!(open_upload_count, 8);

    let pixel_presence_idempotency = IdempotencyContext::new(
        "90".repeat(16),
        "91".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("pixel presence idempotency");
    pixel_room
        .update_presence_idempotent(
            &ServerPixelRoomPresenceUpdateRequest {
                session: member_pixel_session.clone(),
                mutation_id: pixel_presence_idempotency.key.clone(),
                presence: Some(ServerPixelRoomPresenceDraft {
                    position: ServerPixelRoomGridPoint { column: 5, row: 7 },
                    activity: ServerPixelRoomPresenceActivity::Status,
                    furniture_instance_id: None,
                    status_text: "Current presence".to_owned(),
                    ttl_ms: 60_000,
                }),
                updated_at_unix_ms: 12_701,
            },
            &pixel_presence_idempotency,
            86_412_701,
        )
        .expect("publish current pixel presence");
    let stale_pixel_presence_idempotency = IdempotencyContext::new(
        "92".repeat(16),
        "93".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("stale pixel presence idempotency");
    assert_eq!(
        pixel_room
            .update_presence_idempotent(
                &ServerPixelRoomPresenceUpdateRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: stale_pixel_presence_idempotency.key.clone(),
                    presence: Some(ServerPixelRoomPresenceDraft {
                        position: ServerPixelRoomGridPoint { column: 1, row: 1 },
                        activity: ServerPixelRoomPresenceActivity::Status,
                        furniture_instance_id: None,
                        status_text: "Stale presence".to_owned(),
                        ttl_ms: 60_000,
                    }),
                    updated_at_unix_ms: 12_700,
                },
                &stale_pixel_presence_idempotency,
                86_412_700,
            )
            .expect_err("older presence cannot replace current state")
            .kind(),
        ServerPixelRoomErrorKind::RevisionConflict
    );
    let clear_pixel_presence_idempotency = IdempotencyContext::new(
        "94".repeat(16),
        "95".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("clear pixel presence idempotency");
    let (cleared_presence, _) = pixel_room
        .update_presence_idempotent(
            &ServerPixelRoomPresenceUpdateRequest {
                session: member_pixel_session.clone(),
                mutation_id: clear_pixel_presence_idempotency.key.clone(),
                presence: None,
                updated_at_unix_ms: 12_702,
            },
            &clear_pixel_presence_idempotency,
            86_412_702,
        )
        .expect("clear pixel presence with a retained watermark");
    assert!(cleared_presence.presence.is_none());
    let stale_after_clear_idempotency = IdempotencyContext::new(
        "96".repeat(16),
        "97".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("stale presence after clear idempotency");
    assert_eq!(
        pixel_room
            .update_presence_idempotent(
                &ServerPixelRoomPresenceUpdateRequest {
                    session: member_pixel_session.clone(),
                    mutation_id: stale_after_clear_idempotency.key.clone(),
                    presence: Some(ServerPixelRoomPresenceDraft {
                        position: ServerPixelRoomGridPoint { column: 2, row: 2 },
                        activity: ServerPixelRoomPresenceActivity::Moving,
                        furniture_instance_id: None,
                        status_text: String::new(),
                        ttl_ms: 60_000,
                    }),
                    updated_at_unix_ms: 12_701,
                },
                &stale_after_clear_idempotency,
                86_412_701,
            )
            .expect_err("a cleared presence watermark rejects an older recreation")
            .kind(),
        ServerPixelRoomErrorKind::RevisionConflict
    );
    let presence_snapshot = pixel_room
        .snapshot(&ServerPixelRoomSnapshotRequest {
            session: owner_pixel_session.clone(),
            now_unix_ms: 12_703,
        })
        .expect("read room after clearing presence");
    assert!(presence_snapshot.presences.iter().all(|presence| {
        presence.member_id.as_deref() != Some(member_pixel_session.member_id.as_str())
    }));
    exercise_pixel_room_world_v2(&pixel_room, &owner_pixel_session, &member_pixel_session);

    let presence_idempotency = IdempotencyContext::new(
        "70".repeat(16),
        "71".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("presence idempotency");
    let (presence_result, presence_origin) = conversation
        .update_presence_idempotent(
            &ServerConversationPresenceUpdateRequest {
                session: member_conversation_session.clone(),
                mutation_id: presence_idempotency.key.clone(),
                presence: Some(ServerConversationPresenceDraft {
                    state: ServerConversationPresenceState::Focusing,
                    status_text: "Reviewing the group plan".to_owned(),
                    pixel_room: Some(ServerConversationPixelRoomProjection {
                        x_per_mille: 450,
                        y_per_mille: 680,
                        activity: ServerConversationPixelRoomActivity::Furniture,
                        furniture_id: Some(ServerConversationPixelRoomFurnitureId::Desk),
                    }),
                    ttl_ms: 60_000,
                }),
                updated_at_unix_ms: 12_700,
            },
            &presence_idempotency,
            86_412_700,
        )
        .expect("publish member presence");
    assert_eq!(presence_origin, IdempotencyResultOrigin::Executed);
    assert_eq!(presence_result.member_id, session.member_id);

    let directory = conversation
        .directory(&ServerConversationDirectoryRequest {
            session: owner_conversation_session.clone(),
            after_member_id: None,
            limit: 100,
            now_unix_ms: 12_750,
        })
        .expect("owner reads member directory");
    assert_eq!(
        directory.public_history_visibility,
        ServerConversationPublicHistoryVisibility::AllActiveMembers
    );
    assert!(directory.members.iter().any(|member| {
        member.member_id == session.member_id
            && member.role_id == yichen_contracts::SERVER_ROLE_MEMBER_ID
            && member.presence.as_ref().is_some_and(|presence| {
                presence.state == ServerConversationPresenceState::Focusing
                    && presence.pixel_room.as_ref().is_some_and(|room| {
                        room.x_per_mille == 450
                            && room.y_per_mille == 680
                            && room.activity == ServerConversationPixelRoomActivity::Furniture
                            && room.furniture_id
                                == Some(ServerConversationPixelRoomFurnitureId::Desk)
                    })
            })
    }));
    assert!(directory.members.iter().any(|member| {
        member.member_id == current_owner_session.member_id
            && member.role_id == "core_administrator"
    }));

    let owner_presence_idempotency = IdempotencyContext::new(
        "80".repeat(16),
        "81".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("owner presence idempotency");
    conversation
        .update_presence_idempotent(
            &ServerConversationPresenceUpdateRequest {
                session: owner_conversation_session.clone(),
                mutation_id: owner_presence_idempotency.key.clone(),
                presence: Some(ServerConversationPresenceDraft {
                    state: ServerConversationPresenceState::Available,
                    status_text: "Moving through the room".to_owned(),
                    pixel_room: Some(ServerConversationPixelRoomProjection {
                        x_per_mille: 720,
                        y_per_mille: 730,
                        activity: ServerConversationPixelRoomActivity::Moving,
                        furniture_id: None,
                    }),
                    ttl_ms: 60_000,
                }),
                updated_at_unix_ms: 12_760,
            },
            &owner_presence_idempotency,
            86_412_760,
        )
        .expect("publish owner room projection");
    let member_directory = conversation
        .directory(&ServerConversationDirectoryRequest {
            session: member_conversation_session.clone(),
            after_member_id: None,
            limit: 100,
            now_unix_ms: 12_770,
        })
        .expect("member reads owner room projection");
    assert!(member_directory.members.iter().any(|member| {
        member.member_id == current_owner_session.member_id
            && member.presence.as_ref().is_some_and(|presence| {
                presence.pixel_room.as_ref().is_some_and(|room| {
                    room.x_per_mille == 720
                        && room.y_per_mille == 730
                        && room.activity == ServerConversationPixelRoomActivity::Moving
                        && room.furniture_id.is_none()
                })
            })
    }));

    let public_send_idempotency = IdempotencyContext::new(
        "72".repeat(16),
        "73".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("public send idempotency");
    let public_send_request = ServerConversationMessageSendRequest {
        session: member_conversation_session.clone(),
        mutation_id: public_send_idempotency.key.clone(),
        target: ServerConversationMessageTarget::PublicRoom,
        reply_to_message_id: None,
        body_text: "The integration plan is ready for review.".to_owned(),
        created_at_unix_ms: 12_800,
    };
    let (public_send, public_origin) = conversation
        .send_idempotent(&public_send_request, &public_send_idempotency, 86_412_800)
        .expect("member posts to public conversation");
    assert_eq!(public_origin, IdempotencyResultOrigin::Executed);
    assert_eq!(
        public_send.thread.kind,
        ServerConversationThreadKind::PublicRoom
    );
    assert_eq!(public_send.message.author_member_id, session.member_id);
    assert_eq!(
        public_send.message.author_role_id,
        yichen_contracts::SERVER_ROLE_MEMBER_ID
    );
    assert_eq!(public_send.message.author_role_kind, ServerRoleKind::Member);
    let (replayed_public_send, replay_origin) = conversation
        .send_idempotent(&public_send_request, &public_send_idempotency, 86_412_800)
        .expect("public send replay");
    assert_eq!(replay_origin, IdempotencyResultOrigin::Reused);
    assert_eq!(replayed_public_send, public_send);

    let owner_public_messages = conversation
        .messages(&ServerConversationMessagesRequest {
            session: owner_conversation_session.clone(),
            thread_id: public_send.thread.thread_id.clone(),
            before_thread_sequence: None,
            limit: 50,
            now_unix_ms: 12_850,
        })
        .expect("owner reads public conversation");
    assert_eq!(
        owner_public_messages.messages,
        vec![public_send.message.clone()]
    );
    schema_client
        .execute(
            "DELETE FROM yichen_server.conversation_settings WHERE workspace_id = $1",
            &[&initialized.workspace.workspace_id],
        )
        .expect("remove conversation settings to exercise fail-closed reads");
    assert_eq!(
        conversation
            .messages(&ServerConversationMessagesRequest {
                session: owner_conversation_session.clone(),
                thread_id: public_send.thread.thread_id.clone(),
                before_thread_sequence: None,
                limit: 50,
                now_unix_ms: 12_860,
            })
            .expect_err("missing public history settings must not expose messages")
            .kind(),
        ServerConversationErrorKind::CorruptRecord
    );
    schema_client
        .execute(
            "INSERT INTO yichen_server.conversation_settings (
                workspace_id, public_history_visibility, updated_at_unix_ms
             ) VALUES ($1, 'all_active_members', $2)",
            &[&initialized.workspace.workspace_id, &12_870_i64],
        )
        .expect("restore conversation settings");

    let direct_send_idempotency = IdempotencyContext::new(
        "74".repeat(16),
        "75".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("direct send idempotency");
    let (direct_send, direct_origin) = conversation
        .send_idempotent(
            &ServerConversationMessageSendRequest {
                session: owner_conversation_session.clone(),
                mutation_id: direct_send_idempotency.key.clone(),
                target: ServerConversationMessageTarget::DirectMember {
                    member_id: session.member_id.clone(),
                },
                reply_to_message_id: None,
                body_text: "Thanks. I left one note for you.".to_owned(),
                created_at_unix_ms: 12_900,
            },
            &direct_send_idempotency,
            86_412_900,
        )
        .expect("owner sends a direct message");
    assert_eq!(direct_origin, IdempotencyResultOrigin::Executed);
    assert_eq!(
        direct_send.thread.kind,
        ServerConversationThreadKind::Direct
    );
    assert_eq!(
        direct_send.thread.peer_member_id.as_deref(),
        Some(session.member_id.as_str())
    );

    let member_threads = conversation
        .list_threads(&ServerConversationThreadListRequest {
            session: member_conversation_session.clone(),
            snapshot_workspace_event_sequence: None,
            before_workspace_event_sequence: None,
            before_thread_id: None,
            limit: 50,
            now_unix_ms: 12_950,
        })
        .expect("member lists conversation threads");
    let member_direct = member_threads
        .threads
        .iter()
        .find(|thread| thread.thread_id == direct_send.thread.thread_id)
        .expect("member direct thread");
    assert_eq!(
        member_direct.peer_member_id.as_deref(),
        Some(current_owner_session.member_id.as_str())
    );
    assert_eq!(member_direct.unread_count, 1);
    schema_client
        .execute(
            "UPDATE yichen_server.members
             SET status = 'suspended', updated_at_unix_ms = $3
             WHERE workspace_id = $1 AND member_id = $2",
            &[
                &initialized.workspace.workspace_id,
                &session.member_id,
                &12_960_i64,
            ],
        )
        .expect("temporarily suspend member before a public message");
    let snapshot_change_idempotency = IdempotencyContext::new(
        "78".repeat(16),
        "79".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("snapshot change idempotency");
    let (message_while_suspended, _) = conversation
        .send_idempotent(
            &ServerConversationMessageSendRequest {
                session: owner_conversation_session.clone(),
                mutation_id: snapshot_change_idempotency.key.clone(),
                target: ServerConversationMessageTarget::PublicRoom,
                reply_to_message_id: None,
                body_text: "The thread list should now require a refresh.".to_owned(),
                created_at_unix_ms: 12_975,
            },
            &snapshot_change_idempotency,
            86_412_975,
        )
        .expect("advance conversation event snapshot");
    schema_client
        .execute(
            "UPDATE yichen_server.members
             SET status = 'active', updated_at_unix_ms = $3
             WHERE workspace_id = $1 AND member_id = $2",
            &[
                &initialized.workspace.workspace_id,
                &session.member_id,
                &12_977_i64,
            ],
        )
        .expect("reactivate member after the public message");
    let reactivated_member_history = conversation
        .messages(&ServerConversationMessagesRequest {
            session: member_conversation_session.clone(),
            thread_id: public_send.thread.thread_id.clone(),
            before_thread_sequence: None,
            limit: 50,
            now_unix_ms: 12_978,
        })
        .expect("reactivated member reads complete public history");
    assert_eq!(
        reactivated_member_history.messages,
        vec![
            public_send.message.clone(),
            message_while_suspended.message.clone()
        ]
    );
    assert_eq!(
        conversation
            .list_threads(&ServerConversationThreadListRequest {
                session: member_conversation_session.clone(),
                snapshot_workspace_event_sequence: Some(
                    member_threads.snapshot_workspace_event_sequence,
                ),
                before_workspace_event_sequence: None,
                before_thread_id: None,
                limit: 50,
                now_unix_ms: 12_980,
            })
            .expect_err("a changed thread snapshot requires refresh")
            .kind(),
        ServerConversationErrorKind::StaleSnapshot
    );

    let read_idempotency = IdempotencyContext::new(
        "76".repeat(16),
        "77".repeat(32),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("read idempotency");
    let (read_result, read_origin) = conversation
        .mark_read_idempotent(
            &ServerConversationReadRequest {
                session: member_conversation_session.clone(),
                mutation_id: read_idempotency.key.clone(),
                thread_id: direct_send.thread.thread_id.clone(),
                last_read_thread_sequence: direct_send.message.thread_sequence,
                updated_at_unix_ms: 13_000,
            },
            &read_idempotency,
            86_413_000,
        )
        .expect("member advances read cursor");
    assert_eq!(read_origin, IdempotencyResultOrigin::Executed);
    assert_eq!(
        read_result.last_read_thread_sequence,
        direct_send.message.thread_sequence
    );

    let snapshot = monitor_store
        .snapshot(&initialized.workspace.workspace_id, 20)
        .expect("monitor snapshot");
    assert!(snapshot.pending_applications.is_empty());
    assert_eq!(snapshot.members.len(), 2);
    assert!(snapshot.members.iter().any(|record| {
        record.member.member_id == repaired_owner.member_id
            && record.member.role == ServerMemberRole::Owner
    }));
    let monitored_member = snapshot
        .members
        .iter()
        .find(|record| record.member.member_id == first_card.claims.member_id)
        .expect("monitored regular member");
    assert_eq!(
        monitored_member.member.member_id,
        first_card.claims.member_id
    );
    assert_eq!(monitored_member.devices.len(), 2);
    assert_eq!(
        monitored_member.last_successful_interaction_at_unix_ms,
        Some(13_000)
    );
    assert_eq!(
        monitored_member
            .devices
            .iter()
            .find(|device_record| {
                device_record.device.device_id
                    == second_member_device.license().device_id().as_str()
            })
            .expect("second monitored device")
            .last_successful_interaction_at_unix_ms,
        Some(13_000)
    );
    assert_eq!(
        monitored_member
            .devices
            .iter()
            .find(|device_record| {
                device_record.device.device_id == first_member_device.license().device_id().as_str()
            })
            .expect("first monitored device")
            .last_successful_interaction_at_unix_ms,
        None
    );

    let short_session_last_seen: i64 = schema_client
        .query_one(
            "SELECT last_seen_at_unix_ms FROM yichen_server.short_sessions
             WHERE session_id = $1",
            &[&session.session_id],
        )
        .expect("session liveness query")
        .get(0);
    assert_eq!(short_session_last_seen, 12_200);

    let revoked_device = membership_service
        .revoke_member_device(
            &initialized.workspace.workspace_id,
            &first_card.claims.member_id,
            second_member_device.license().device_id().as_str(),
            13_500,
        )
        .expect("revoke second device");
    assert_eq!(
        revoked_device.status,
        yichen_server::ServerMemberDeviceStatus::Revoked
    );
    assert_eq!(revoked_device.revoked_at_unix_ms, Some(13_500));
    {
        let session_service = ServerSessionService::new(&session_store, &mut challenges);
        assert_eq!(
            session_service
                .refresh(&session.session_id, 13_600)
                .expect_err("device revocation invalidates existing sessions")
                .kind(),
            ServerSessionErrorKind::SessionInactive
        );
    }
    let revoked_session_state: String = schema_client
        .query_one(
            "SELECT state FROM yichen_server.short_sessions WHERE session_id = $1",
            &[&session.session_id],
        )
        .expect("revoked session state")
        .get(0);
    assert_eq!(revoked_session_state, "revoked");
    assert_eq!(
        conversation
            .directory(&ServerConversationDirectoryRequest {
                session: member_conversation_session,
                after_member_id: None,
                limit: 20,
                now_unix_ms: 13_650,
            })
            .expect_err("revoked member session cannot read conversation")
            .kind(),
        ServerConversationErrorKind::AccessDenied
    );

    assert_eq!(
        membership_service
            .load_or_reissue_member_card(
                &initialized.workspace.workspace_id,
                member_identity.identity().person_id().as_str(),
                second_member_device.license().device_id().as_str(),
                13_700,
                10_000_000,
            )
            .expect_err("revoked device cannot receive a card")
            .kind(),
        ServerMembershipErrorKind::NotFound
    );
    let remaining_device_card = membership_service
        .load_or_reissue_member_card(
            &initialized.workspace.workspace_id,
            member_identity.identity().person_id().as_str(),
            first_member_device.license().device_id().as_str(),
            13_700,
            10_000_000,
        )
        .expect("reissue card for remaining device");

    for index in 0_u64..9 {
        session_store
            .insert_bounded_session(&ShortSessionRecord {
                account_authorization: None,
                session_id: format!("{:#032x}", index + 1).replace("0x", "00"),
                workspace_id: session.workspace_id.clone(),
                server_id: session.server_id.clone(),
                member_id: session.member_id.clone(),
                person_id: session.person_id.clone(),
                device_id: session.device_id.clone(),
                policy_generation: session.policy_generation,
                state: ServerSessionState::Active,
                created_at_unix_ms: 20_000 + index,
                last_seen_at_unix_ms: 20_000 + index,
                idle_expires_at_unix_ms: 30_000 + index,
                expires_at_unix_ms: 40_000 + index,
            })
            .expect("bounded test session");
    }
    let retained_sessions: i64 = schema_client
        .query_one(
            "SELECT count(*) FROM yichen_server.short_sessions
             WHERE workspace_id = $1 AND member_id = $2 AND device_id = $3",
            &[
                &session.workspace_id,
                &session.member_id,
                &session.device_id,
            ],
        )
        .expect("bounded session count")
        .get(0);
    assert_eq!(retained_sessions, 8);
    assert_eq!(
        remaining_device_card.claims.policy_generation,
        second_card.claims.policy_generation + 1
    );
    assert_eq!(remaining_device_card.claims.allowed_devices.len(), 1);
    assert_eq!(
        remaining_device_card.claims.allowed_devices[0].device_id,
        first_member_device.license().device_id().as_str()
    );

    let remaining_hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT,
        trace: TraceContext::root("77".repeat(16), "88".repeat(8)).expect("trace"),
        handshake_id: "99".repeat(16),
        target_workspace_id: initialized.workspace.workspace_id.clone(),
        person_id: member_identity.identity().person_id().as_str().to_owned(),
        device_id: first_member_device
            .license()
            .device_id()
            .as_str()
            .to_owned(),
        intent: RemoteHandshakeIntent::MemberAuthentication,
        requested_capabilities: vec!["workspace.page.read".to_owned()],
        client_nonce: "aa".repeat(32),
        client_time_unix_ms: 13_700,
    };
    let remaining_challenge = challenges
        .issue(
            &remaining_hello,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            13_800,
            30_000,
        )
        .expect("remaining device challenge");
    let remaining_proof = create_device_challenge_proof(
        &remaining_hello,
        &remaining_challenge,
        &first_member_device,
        13_900,
    )
    .expect("remaining device proof");
    let mut session_service = ServerSessionService::new(&session_store, &mut challenges);
    let remaining_session = session_service
        .establish(
            &remaining_hello,
            &remaining_challenge,
            &remaining_proof,
            first_member_device.license(),
            &remaining_device_card,
            13_900,
        )
        .expect("remaining device session");
    session_service
        .refresh(&remaining_session.session_id, 14_000)
        .expect("remaining device stays usable");

    let suspended = membership_service
        .set_member_status(
            &initialized.workspace.workspace_id,
            &first_card.claims.member_id,
            ServerMemberStatus::Suspended,
            15_000,
        )
        .expect("suspend member");
    assert_eq!(suspended.status, ServerMemberStatus::Suspended);
    assert_eq!(
        suspended.policy_generation,
        second_card.claims.policy_generation + 2
    );
    assert_eq!(
        session_service
            .refresh(&remaining_session.session_id, 15_100)
            .expect_err("suspension revokes session")
            .kind(),
        ServerSessionErrorKind::SessionInactive
    );

    let final_snapshot = monitor_store
        .snapshot(&initialized.workspace.workspace_id, 20)
        .expect("final monitor snapshot");
    assert_eq!(final_snapshot.members.len(), 2);
    let final_member = final_snapshot
        .members
        .iter()
        .find(|record| record.member.member_id == first_card.claims.member_id)
        .expect("final regular member");
    assert_eq!(final_member.member.status, ServerMemberStatus::Suspended);
    assert_eq!(
        final_member.last_successful_interaction_at_unix_ms,
        Some(13_000)
    );
    let final_revoked_device = final_member
        .devices
        .iter()
        .find(|record| {
            record.device.device_id == second_member_device.license().device_id().as_str()
        })
        .expect("revoked device in monitor");
    assert_eq!(
        final_revoked_device.device.status,
        yichen_server::ServerMemberDeviceStatus::Revoked
    );
    assert_eq!(final_revoked_device.device.revoked_at_unix_ms, Some(13_500));
    let member_count: i64 = schema_client
        .query_one(
            "SELECT count(*) FROM yichen_server.members
             WHERE workspace_id = $1 AND person_id = $2",
            &[
                &initialized.workspace.workspace_id,
                &member_identity.identity().person_id().as_str(),
            ],
        )
        .expect("member count")
        .get(0);
    assert_eq!(member_count, 1);
    let device_count: i64 = schema_client
        .query_one(
            "SELECT count(*) FROM yichen_server.member_devices WHERE member_id = $1",
            &[&first_card.claims.member_id],
        )
        .expect("member device count")
        .get(0);
    assert_eq!(device_count, 2);
    let retired_session_count: i64 = schema_client
        .query_one(
            "SELECT count(*) FROM yichen_server.short_sessions WHERE session_id = $1",
            &[&session.session_id],
        )
        .expect("retired session cleanup")
        .get(0);
    assert_eq!(retired_session_count, 0);

    let beichen_page_store = PostgresServerWorkspacePageStore::new(
        catalog
            .connect(&target)
            .expect("Beichen projection connection"),
    );
    let beichen_exports = beichen_page_store
        .content_exports(&initialized.workspace.workspace_id)
        .expect("list configurable server content");
    let beichen_export = beichen_exports
        .iter()
        .find(|content| content.content_id == "server.beichen_chat")
        .expect("Beichen chat is a built-in configurable export");
    assert_eq!(
        beichen_export.module_kind,
        Some(yichen_contracts::WorkspaceFixedModuleKind::BeichenChat)
    );
    assert!(!beichen_export.enabled);
    assert_eq!(
        beichen_export.source_availability,
        yichen_contracts::WorkspacePageAvailability::Available
    );
    assert_eq!(
        beichen_export.allowed_role_ids,
        vec![
            "administrator".to_owned(),
            "core_administrator".to_owned(),
            "member".to_owned(),
        ]
    );
    let pixel_policy_store = PostgresPolicyStore::new(
        catalog
            .connect(&target)
            .expect("pixel-room policy connection"),
    );
    let pixel_generation = pixel_policy_store
        .snapshot(&initialized.workspace.workspace_id)
        .expect("policy before restricting pixel room")
        .policy_generation;
    beichen_page_store
        .set_content_access(
            &initialized.workspace.workspace_id,
            "server.pixel_room",
            true,
            &[SERVER_ROLE_CORE_ADMINISTRATOR_ID.to_owned()],
            pixel_generation,
            15_400,
        )
        .expect("restrict pixel room to core administrators");
    let restricted_pixel_export = beichen_page_store
        .content_exports(&initialized.workspace.workspace_id)
        .expect("pixel-room export after role restriction")
        .into_iter()
        .find(|content| content.content_id == "server.pixel_room")
        .expect("pixel-room export");
    assert_eq!(
        restricted_pixel_export.allowed_role_ids,
        vec![SERVER_ROLE_CORE_ADMINISTRATOR_ID.to_owned()]
    );
    let beichen_owner_session = owner_sessions
        .establish_owner_local(
            &initialized.workspace.workspace_id,
            &initialized.owner.person_id,
            &initialized.owner.device_id,
            15_500,
        )
        .expect("fresh owner session for Beichen controls");
    let initial_beichen_page = beichen_page_store
        .page_for_session(&ServerWorkspacePageRequest {
            workspace_id: beichen_owner_session.workspace_id.clone(),
            session_id: beichen_owner_session.session_id.clone(),
            member_id: beichen_owner_session.member_id.clone(),
            session_policy_generation: beichen_owner_session.policy_generation,
        })
        .expect("Beichen enabled page");
    assert!(
        initial_beichen_page
            .fixed_modules
            .iter()
            .all(|module| module.module_id != "server.beichen_chat")
    );
    assert!(initial_beichen_page.fixed_modules.iter().any(|module| {
        module.module_id == "server.conversation"
            && module.availability == yichen_contracts::WorkspacePageAvailability::Available
    }));
    beichen_page_store
        .set_content_enabled(
            &initialized.workspace.workspace_id,
            "server.beichen_chat",
            false,
            15_600,
        )
        .expect("owner disables only Beichen chat");
    let disabled_beichen_owner_session = owner_sessions
        .establish_owner_local(
            &initialized.workspace.workspace_id,
            &initialized.owner.person_id,
            &initialized.owner.device_id,
            15_700,
        )
        .expect("refresh owner session after disabling Beichen");
    let disabled_beichen_page = beichen_page_store
        .page_for_session(&ServerWorkspacePageRequest {
            workspace_id: disabled_beichen_owner_session.workspace_id.clone(),
            session_id: disabled_beichen_owner_session.session_id.clone(),
            member_id: disabled_beichen_owner_session.member_id.clone(),
            session_policy_generation: disabled_beichen_owner_session.policy_generation,
        })
        .expect("disabled Beichen still projects as blocked");
    assert!(
        disabled_beichen_page
            .fixed_modules
            .iter()
            .all(|module| module.module_id != "server.beichen_chat")
    );
    assert!(disabled_beichen_page.fixed_modules.iter().any(|module| {
        module.module_id == "server.conversation"
            && module.availability == yichen_contracts::WorkspacePageAvailability::Available
    }));
    beichen_page_store
        .set_content_enabled(
            &initialized.workspace.workspace_id,
            "server.beichen_chat",
            true,
            15_800,
        )
        .expect("owner re-enables Beichen chat");

    assert!(
        registration_store
            .delete_entry_secret(&initialized.workspace.workspace_id, 16_000)
            .expect("disable and remove password")
    );
    let password_disabled = registration_store
        .registration_policy(&initialized.workspace.workspace_id)
        .expect("disabled password policy");
    assert!(!password_disabled.password_required);
    assert_eq!(password_disabled.revision, registration_policy.revision + 1);
    assert_eq!(
        registration_store
            .entry_secret(&initialized.workspace.workspace_id)
            .expect_err("password record removed")
            .kind(),
        yichen_server::ServerRegistrationErrorKind::NotFound
    );

    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

fn exercise_pixel_room_world_v2(
    store: &PostgresPixelRoomStore,
    owner: &ServerPixelRoomSessionRequest,
    member: &ServerPixelRoomSessionRequest,
) {
    use serde_json::{Value, json};
    fn read(
        store: &PostgresPixelRoomStore,
        session: &ServerPixelRoomSessionRequest,
        channel: ServerPixelRoomWorldChannel,
    ) -> Value {
        let mut encoded = String::new();
        let mut offset = 0;
        let mut revision = None;
        let mut source_revision = None;
        loop {
            let range = store
                .world_read_range(&ServerPixelRoomWorldReadRequest {
                    session: session.clone(),
                    channel,
                    byte_offset: offset,
                    max_bytes: 32768,
                    expected_revision: revision,
                    expected_source_revision: source_revision,
                    now_unix_ms: 12_710,
                })
                .expect("read one stable world revision");
            assert_eq!(range.current_member_id, session.member_id);
            revision = Some(range.revision);
            source_revision = Some(range.source_revision);
            assert!(range.fragment.len() <= 32768);
            encoded.push_str(&range.fragment);
            match range.next_byte_offset {
                Some(next) => offset = next,
                None => break,
            }
        }
        let mut world: Value = serde_json::from_str(&encoded).expect("world json");
        world["revision"] = json!(revision.expect("revision"));
        world
    }
    fn mutation(seed: &str) -> IdempotencyContext {
        let fingerprint = hex(&Sha256::digest(seed.as_bytes()));
        IdempotencyContext::new(
            fingerprint[..32].to_owned(),
            fingerprint,
            WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
        )
        .expect("world idempotency")
    }
    fn save(
        store: &PostgresPixelRoomStore,
        session: &ServerPixelRoomSessionRequest,
        world: &Value,
        mode: ServerPixelRoomWorldSaveMode,
        expected: u64,
        seed: &str,
    ) -> Result<u64, yichen_server::ServerPixelRoomError> {
        let encoded = serde_json::to_string(world).expect("encoded");
        let mut fragments = Vec::new();
        let mut offset = 0;
        while offset < encoded.len() {
            let mut end = (offset + 32768).min(encoded.len());
            while !encoded.is_char_boundary(end) {
                end -= 1;
            }
            fragments.push(encoded[offset..end].to_owned());
            offset = end;
        }
        let upload_id = hex(&Sha256::digest(format!("upload:{seed}").as_bytes()))[..32].to_owned();
        let mut revision = expected;
        for (index, fragment) in fragments.iter().enumerate() {
            let key = mutation(&format!("{seed}:{index}"));
            let result = store.world_write_part_idempotent(
                &ServerPixelRoomWorldWritePartRequest {
                    session: session.clone(),
                    mutation_id: key.key.clone(),
                    upload_id: upload_id.clone(),
                    mode,
                    expected_revision: expected,
                    part_index: index as u16,
                    part_count: fragments.len() as u16,
                    total_byte_length: encoded.len() as u32,
                    fragment: fragment.clone(),
                    updated_at_unix_ms: 12_720,
                },
                &key,
                86_412_720,
            );
            let (progress, _) = match result {
                Ok(progress) => progress,
                Err(error) => {
                    let abort = mutation(&format!("{seed}:abort"));
                    store
                        .world_abort_upload_idempotent(
                            &yichen_contracts::ServerPixelRoomWorldUploadAbortRequest {
                                session: session.clone(),
                                mutation_id: abort.key.clone(),
                                upload_id: upload_id.clone(),
                                updated_at_unix_ms: 12_720,
                            },
                            &abort,
                            86_412_720,
                        )
                        .expect("negative fixture releases its partial transfer");
                    return Err(error);
                }
            };
            assert_eq!(progress.committed, index + 1 == fragments.len());
            revision = progress.revision;
        }
        Ok(revision)
    }
    let original = store
        .document(&ServerPixelRoomDocumentGetRequest {
            session: owner.clone(),
            now_unix_ms: 12_710,
        })
        .expect("legacy retained");
    let mut world = read(store, owner, ServerPixelRoomWorldChannel::Published);
    assert_eq!(world["ownerId"], format!("server:{}", owner.workspace_id));
    assert_eq!(world["schemaVersion"], 3);
    assert_eq!(world["maps"][0]["columns"], 32);
    assert_eq!(world["maps"][0]["rows"], 28);
    assert!(
        world["maps"]
            .as_array()
            .expect("maps")
            .iter()
            .any(|map| map["ownership"]["ownerId"] == member.member_id)
    );
    assert!(
        world["avatars"]
            .as_array()
            .expect("avatars")
            .iter()
            .any(|avatar| avatar["id"] == format!("beichen:{}", member.member_id))
    );
    assert!(serde_json::to_string(&world).expect("world").len() > 56 * 1024);
    // The administrator deliberately opens the common area, preserving the
    // original v1 record rather than making compatibility data the live owner.
    let home = &mut world["maps"][0];
    for tile in home["tiles"].as_array_mut().expect("tiles") {
        tile["walkableOverride"] = json!(true);
    }
    home["furniture"] = json!([]);
    let mut public_space = home.clone();
    public_space["id"] = json!("administrator-created");
    public_space["name"] = json!("List-only public space");
    public_space["columns"] = json!(4);
    public_space["rows"] = json!(4);
    public_space["entry"] = json!({"column":1,"row":1});
    public_space["portals"] = json!([]);
    let mut tile = home["tiles"][0].clone();
    tile["walkableOverride"] = json!(false);
    public_space["tiles"] = json!(vec![tile; 16]);
    public_space["tiles"][5]["walkableOverride"] = json!(true);
    world["maps"]
        .as_array_mut()
        .expect("maps")
        .push(public_space);
    assert_eq!(
        save(
            store,
            owner,
            &world,
            ServerPixelRoomWorldSaveMode::Publish,
            0,
            "world-v2-owner-publish"
        )
        .expect("admin publishes public layout"),
        1
    );
    let mut old_admin_draft = read(store, owner, ServerPixelRoomWorldChannel::Published);
    old_admin_draft["maps"][0]["name"] = json!("Administrator layout from older draft");
    let mut shared = read(store, member, ServerPixelRoomWorldChannel::Published);
    let private_index = shared["maps"]
        .as_array()
        .expect("maps")
        .iter()
        .position(|map| map["ownership"]["ownerId"] == member.member_id)
        .expect("private room");
    let instance = &mut shared["maps"][private_index]["furniture"][0];
    instance["content"] = json!([{"id":"v2-note","authorId":member.member_id,"authorName":"spoofed name","createdAt":"2026-10-01T00:00:00.000Z","content":{"kind":"text","text":"共享内容"}}]);
    instance["currentContentId"] = json!("v2-note");
    instance["switchedBy"] = json!({"memberId":member.member_id,"displayName":"spoofed name"});
    let member_avatar = shared["avatars"]
        .as_array_mut()
        .expect("avatars")
        .iter_mut()
        .find(|avatar| avatar["id"] == format!("member:{}", member.member_id))
        .expect("member avatar");
    member_avatar["image"]["url"] =
        json!("/pixel-room/v3/characters/frames/02/movement-down-0.png");
    shared["characterDefinitions"] = json!([{"id":"member-character","ownerId":member.member_id,"name":"Personal member character","image":shared["avatars"][0]["image"].clone()}]);
    assert_eq!(
        save(
            store,
            member,
            &shared,
            ServerPixelRoomWorldSaveMode::Shared,
            1,
            "world-v2-shared"
        )
        .expect("member shares current content"),
        2
    );
    assert_eq!(
        save(
            store,
            owner,
            &old_admin_draft,
            ServerPixelRoomWorldSaveMode::Publish,
            2,
            "world-v2-old-admin-draft"
        )
        .expect("publishing old layout preserves newer shared content and foreign avatars"),
        3
    );
    let merged = read(store, owner, ServerPixelRoomWorldChannel::Published);
    assert_eq!(
        merged["maps"][private_index]["furniture"][0]["currentContentId"],
        "v2-note"
    );
    assert_eq!(
        merged["avatars"]
            .as_array()
            .expect("avatars")
            .iter()
            .find(|avatar| avatar["id"] == format!("member:{}", member.member_id))
            .expect("latest member avatar")["image"]["url"],
        "/pixel-room/v3/characters/frames/02/movement-down-0.png"
    );
    assert_eq!(
        merged["characterDefinitions"],
        shared["characterDefinitions"]
    );
    let mut forbidden_admin = merged.clone();
    forbidden_admin["maps"][private_index]["name"] =
        json!("Administrator cannot edit a foreign private room");
    assert_eq!(
        save(
            store,
            owner,
            &forbidden_admin,
            ServerPixelRoomWorldSaveMode::Draft,
            0,
            "world-v2-admin-foreign-private"
        )
        .expect_err("owner role does not override private-room ownership")
        .kind(),
        ServerPixelRoomErrorKind::StructureForbidden
    );
    let mut draft = read(store, member, ServerPixelRoomWorldChannel::Draft);
    assert_eq!(draft["revision"], 0);
    assert_ne!(
        draft["maps"][private_index]["furniture"][0]["switchedBy"]["displayName"],
        "spoofed name"
    );
    draft["maps"][private_index]["name"] = json!("Member edited room");
    assert_eq!(
        save(
            store,
            member,
            &draft,
            ServerPixelRoomWorldSaveMode::Draft,
            0,
            "world-v2-private-draft"
        )
        .expect("member edits own draft"),
        1
    );
    assert_eq!(
        read(store, member, ServerPixelRoomWorldChannel::Published)["maps"][private_index]["name"],
        shared["maps"][private_index]["name"]
    );
    assert_eq!(
        save(
            store,
            member,
            &draft,
            ServerPixelRoomWorldSaveMode::Publish,
            3,
            "world-v2-private-publish"
        )
        .expect("member publishes only own room"),
        4
    );
    let mut forbidden = read(store, member, ServerPixelRoomWorldChannel::Draft);
    forbidden["maps"][0]["name"] = json!("Not permitted");
    assert_eq!(
        save(
            store,
            member,
            &forbidden,
            ServerPixelRoomWorldSaveMode::Draft,
            1,
            "world-v2-foreign-draft"
        )
        .expect_err("member cannot decorate public map")
        .kind(),
        ServerPixelRoomErrorKind::StructureForbidden
    );
    let mut forbidden_public = read(store, member, ServerPixelRoomWorldChannel::Draft);
    let mut public = forbidden_public["maps"][0].clone();
    public["id"] = json!("member-public-space");
    public["portals"] = json!([]);
    forbidden_public["maps"]
        .as_array_mut()
        .expect("maps")
        .push(public);
    assert_eq!(
        save(
            store,
            member,
            &forbidden_public,
            ServerPixelRoomWorldSaveMode::Draft,
            1,
            "world-v2-member-public-create"
        )
        .expect_err("regular member cannot create a public space")
        .kind(),
        ServerPixelRoomErrorKind::StructureForbidden
    );
    assert_eq!(
        save(
            store,
            member,
            &shared,
            ServerPixelRoomWorldSaveMode::Shared,
            1,
            "world-v2-stale"
        )
        .expect_err("stale global save cannot overwrite newer world")
        .kind(),
        ServerPixelRoomErrorKind::RevisionConflict
    );
    let foreign_private = merged["maps"]
        .as_array()
        .expect("maps")
        .iter()
        .find(|map| {
            map["ownership"]["kind"] == "personal"
                && map["ownership"]["ownerId"] != member.member_id
        })
        .expect("foreign private room");
    let visit_key = mutation("world-v2-visit-foreign-private");
    let visit = ServerPixelRoomWorldPresenceUpdateRequest {
        session: member.clone(),
        mutation_id: visit_key.key.clone(),
        actor_kind: ServerPixelRoomWorldActorKind::Member,
        beichen_placement_intent: None,
        view_id: "ef".repeat(16),
        updated_at_unix_ms: 12_728,
        presence: Some(ServerPixelRoomWorldPresenceDraft {
            map_id: foreign_private["id"].as_str().expect("map id").to_owned(),
            position: ServerPixelRoomWorldPoint {
                column: foreign_private["entry"]["column"].as_u64().expect("column") as u16,
                row: foreign_private["entry"]["row"].as_u64().expect("row") as u16,
            },
            pose: ServerPixelRoomWorldPose::Standing,
            direction: Some(ServerPixelRoomWorldDirection::Down),
            action: Some(ServerPixelRoomWorldCharacterAction::Idle),
            status_text: "Visiting".to_owned(),
            furniture_instance_id: None,
            use_point_id: None,
            ttl_ms: 600_000,
        }),
    };
    assert!(
        store
            .world_update_presence_idempotent(&visit, &visit_key, 86_412_728)
            .expect("members may visit any private map without edit rights")
            .0
            .accepted
    );
    let leave_key = mutation("world-v2-leave-foreign-private");
    store
        .world_update_presence_idempotent(
            &ServerPixelRoomWorldPresenceUpdateRequest {
                mutation_id: leave_key.key.clone(),
                presence: None,
                updated_at_unix_ms: 12_729,
                ..visit
            },
            &leave_key,
            86_412_729,
        )
        .expect("release isolated visitor lease");
    let key = mutation("world-v2-member-presence");
    let view_id = "ab".repeat(16);
    let entry = &shared["maps"][private_index]["entry"];
    let request = ServerPixelRoomWorldPresenceUpdateRequest {
        session: member.clone(),
        mutation_id: key.key.clone(),
        actor_kind: ServerPixelRoomWorldActorKind::Beichen,
        beichen_placement_intent: None,
        view_id: view_id.clone(),
        presence: Some(ServerPixelRoomWorldPresenceDraft {
            map_id: shared["maps"][private_index]["id"]
                .as_str()
                .expect("map id")
                .to_owned(),
            position: ServerPixelRoomWorldPoint {
                column: entry["column"].as_u64().expect("entry column") as u16,
                row: entry["row"].as_u64().expect("entry row") as u16,
            },
            pose: ServerPixelRoomWorldPose::Standing,
            direction: Some(ServerPixelRoomWorldDirection::Left),
            action: Some(ServerPixelRoomWorldCharacterAction::WorkSeated),
            status_text: "Working".to_owned(),
            furniture_instance_id: None,
            use_point_id: None,
            ttl_ms: 600_000,
        }),
        updated_at_unix_ms: 12_730,
    };
    store
        .world_update_presence_idempotent(&request, &key, 86_412_730)
        .expect("only own member AI projection");
    let presence = store
        .world_presences(&ServerPixelRoomPresenceListRequest {
            session: member.clone(),
            now_unix_ms: 12_731,
        })
        .expect("read v2 presence");
    assert!(presence.actors.iter().any(|actor| actor.actor_id
        == format!("beichen:{}", member.member_id)
        && actor.member_id.as_deref() == Some(member.member_id.as_str())));
    let actor = presence
        .actors
        .iter()
        .find(|actor| actor.actor_id == format!("beichen:{}", member.member_id))
        .expect("directional presence");
    assert_eq!(actor.direction, Some(ServerPixelRoomWorldDirection::Left));
    assert_eq!(
        actor.action,
        Some(ServerPixelRoomWorldCharacterAction::WorkSeated)
    );
    assert!(
        presence
            .actors
            .iter()
            .any(|actor| actor.actor_id == "beichen:server" && actor.member_id.is_none())
    );
    let second_key = mutation("world-v2-second-view");
    let mut second = request.clone();
    second.mutation_id = second_key.key.clone();
    second.view_id = "cd".repeat(16);
    second.updated_at_unix_ms = 12_732;
    second.presence.as_mut().expect("presence").direction =
        Some(ServerPixelRoomWorldDirection::Right);
    second.presence.as_mut().expect("presence").status_text = "Second view".to_owned();
    store
        .world_update_presence_idempotent(&second, &second_key, 86_412_732)
        .expect("second source lease");
    let close_key = mutation("world-v2-close-newest-view");
    store
        .world_update_presence_idempotent(
            &ServerPixelRoomWorldPresenceUpdateRequest {
                mutation_id: close_key.key.clone(),
                presence: None,
                updated_at_unix_ms: 12_734,
                ..second.clone()
            },
            &close_key,
            86_412_734,
        )
        .expect("close newest view only");
    let retained = store
        .world_presences(&ServerPixelRoomPresenceListRequest {
            session: member.clone(),
            now_unix_ms: 12_735,
        })
        .expect("other view keeps actor live");
    let matching = retained
        .actors
        .iter()
        .filter(|actor| actor.actor_id == format!("beichen:{}", member.member_id))
        .collect::<Vec<_>>();
    assert_eq!(matching.len(), 1);
    assert_eq!(
        matching[0].direction,
        Some(ServerPixelRoomWorldDirection::Right)
    );
    assert_eq!(matching[0].status_text, "Second view");
    let stale_key = mutation("world-v2-stale-third-view");
    let stale = ServerPixelRoomWorldPresenceUpdateRequest {
        mutation_id: stale_key.key.clone(),
        view_id: "ef".repeat(16),
        updated_at_unix_ms: 12_731,
        ..request.clone()
    };
    assert!(
        !store
            .world_update_presence_idempotent(&stale, &stale_key, 86_412_731)
            .expect("stale intent ignored without a live lease")
            .0
            .accepted
    );
    let close_key = mutation("world-v2-close-last-view");
    store
        .world_update_presence_idempotent(
            &ServerPixelRoomWorldPresenceUpdateRequest {
                mutation_id: close_key.key.clone(),
                presence: None,
                updated_at_unix_ms: 12_736,
                ..request
            },
            &close_key,
            86_412_736,
        )
        .expect("last close releases actor");
    let closed = store
        .world_presences(&ServerPixelRoomPresenceListRequest {
            session: member.clone(),
            now_unix_ms: 12_737,
        })
        .expect("closed AI remains asleep");
    assert!(closed.actors.iter().any(|actor| actor.actor_id
        == format!("beichen:{}", member.member_id)
        && actor.pose == ServerPixelRoomWorldPose::Lying));
    let mut seated_world = read(store, owner, ServerPixelRoomWorldChannel::Published);
    seated_world["furnitureDefinitions"].as_array_mut().expect("definitions").push(json!({"id":"capacity-chair","version":1,"name":"Chair","category":"test","footprint":{"columns":3,"rows":1},"renderHeight":3,"blocking":true,"layer":"object","capacity":2,"image":{"kind":"builtin","color":"#765A42","accentColor":"#947252","edgeColor":"#463522","pattern":"solid","width":72,"height":72},"anchor":{"x":0.5,"y":1},"animations":{},"supportedOrientations":["down"],"orientationImages":{},"usePoints":(0..3).map(|index|json!({"id":format!("seat-{index}"),"position":{"column":index,"row":0},"approach":{"column":index,"row":1},"direction":"down","pose":"sitting","capacity":1,"positions":{"down":{"x":(index as f64+0.5)/3.0,"y":0.75}}})).collect::<Vec<_>>(),"actions":[{"id":"sit","name":"Sit","usePointId":null,"usePointIds":["seat-0","seat-1","seat-2"],"duration":"using","characterAction":"sit","characterDirection":"auto","effects":[{"kind":"state","text":"Seated","pose":"sitting"}]}]}));
    seated_world["maps"][0]["furniture"] = json!([{"id":"capacity-chair","definitionId":"capacity-chair","definitionVersion":1,"position":{"column":2,"row":2},"orientation":"down","blockingOverride":null,"actions":null,"content":[],"currentContentId":null,"switchedBy":null}]);
    assert_eq!(
        save(
            store,
            owner,
            &seated_world,
            ServerPixelRoomWorldSaveMode::Publish,
            4,
            "world-v2-capacity-layout"
        )
        .expect("publish normalized multi-point chair"),
        5
    );
    let seat_request = |session: &ServerPixelRoomSessionRequest, kind, index: u16, seed: &str| {
        let key = mutation(seed);
        let request = ServerPixelRoomWorldPresenceUpdateRequest {
            session: session.clone(),
            mutation_id: key.key.clone(),
            actor_kind: kind,
            beichen_placement_intent: None,
            view_id: hex(&Sha256::digest(seed.as_bytes()))[..32].to_owned(),
            presence: Some(ServerPixelRoomWorldPresenceDraft {
                map_id: "home".to_owned(),
                position: ServerPixelRoomWorldPoint {
                    column: 2 + index,
                    row: 2,
                },
                pose: ServerPixelRoomWorldPose::Sitting,
                direction: Some(ServerPixelRoomWorldDirection::Down),
                action: Some(ServerPixelRoomWorldCharacterAction::Sit),
                status_text: "Seated".to_owned(),
                furniture_instance_id: Some("capacity-chair".to_owned()),
                use_point_id: Some(format!("seat-{index}")),
                ttl_ms: 600_000,
            }),
            updated_at_unix_ms: 12_750,
        };
        (request, key)
    };
    let (owner_seat, owner_key) = seat_request(
        owner,
        ServerPixelRoomWorldActorKind::Member,
        0,
        "capacity-owner",
    );
    store
        .world_update_presence_idempotent(&owner_seat, &owner_key, 86_412_750)
        .expect("first actor first point");
    let (member_seat, member_key) = seat_request(
        member,
        ServerPixelRoomWorldActorKind::Member,
        1,
        "capacity-member",
    );
    store
        .world_update_presence_idempotent(&member_seat, &member_key, 86_412_750)
        .expect("second actor second point");
    let (third, third_key) = seat_request(
        member,
        ServerPixelRoomWorldActorKind::Beichen,
        2,
        "capacity-third",
    );
    assert_eq!(
        store
            .world_update_presence_idempotent(&third, &third_key, 86_412_750)
            .expect_err("furniture total capacity bounds different points")
            .kind(),
        ServerPixelRoomErrorKind::FurnitureOccupied
    );
    let release_key = mutation("capacity-release-owner");
    store
        .world_update_presence_idempotent(
            &ServerPixelRoomWorldPresenceUpdateRequest {
                mutation_id: release_key.key.clone(),
                presence: None,
                updated_at_unix_ms: 12_751,
                ..owner_seat
            },
            &release_key,
            86_412_751,
        )
        .expect("release frees capacity");
    let (mut same_point, same_point_key) = seat_request(
        member,
        ServerPixelRoomWorldActorKind::Beichen,
        1,
        "capacity-same-point",
    );
    same_point.updated_at_unix_ms = 12_752;
    assert_eq!(
        store
            .world_update_presence_idempotent(&same_point, &same_point_key, 86_412_752)
            .expect_err("one point remains reserved")
            .kind(),
        ServerPixelRoomErrorKind::FurnitureOccupied
    );
    let (mut available, available_key) = seat_request(
        member,
        ServerPixelRoomWorldActorKind::Beichen,
        2,
        "capacity-third-available",
    );
    available.updated_at_unix_ms = 12_752;
    store
        .world_update_presence_idempotent(&available, &available_key, 86_412_752)
        .expect("different point succeeds after capacity release");
    assert_eq!(
        store
            .document(&ServerPixelRoomDocumentGetRequest {
                session: owner.clone(),
                now_unix_ms: 12_740
            })
            .expect("v1 still retained"),
        original
    );
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn server_accounts_preserve_actor_bindings_and_revoke_credentials() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").unwrap())
        .canonicalize()
        .unwrap();
    let root = std::env::temp_dir().join(format!(
        "yichen-account-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("x".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let catalog = manager.database_catalog().unwrap();
    let secrets = MemoryStore::default();
    let identity_service = FormalIdentityPackageService::new();
    let owner_password =
        SecretInput::from_utf8("account test owner identity password".into()).unwrap();
    let mut owner_creation = identity_service
        .create_at_path(
            &root.join("owner.yid"),
            "account-test-owner",
            "Owner",
            &owner_password,
            1_000,
        )
        .unwrap();
    owner_creation.confirm_backup();
    let unlocked = owner_creation.into_unlocked().unwrap();
    let device_service = DeviceRegistrationService::new(&secrets);
    let device = device_service
        .register_current_device(
            &root.join("owner.ydevice"),
            &unlocked,
            "Owner device",
            DeviceType::Desktop,
            2_000,
        )
        .unwrap();
    let server_root = root.join("server-workspace");
    let initialized = ServerInitializationService::new(&secrets)
        .initialize(
            &server_root,
            &catalog,
            unlocked.identity(),
            &device,
            &ServerInitializationRequest {
                display_name: "Account integration server".into(),
                candidate_addresses: vec!["https://127.0.0.1:28451".into()],
                created_at_unix_ms: 3_000,
                license_expires_at_unix_ms: Some(86_403_000),
            },
        )
        .unwrap();
    let target = DatabaseTarget::workspace(
        &WorkspaceDatabaseKey::new(initialized.database_key().to_owned()).unwrap(),
    );
    let active_runtime = ServerRuntimeCredentialService::new(&secrets)
        .load_active(&server_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
        .unwrap();
    let signing_material = ServerRuntimeSealedMaterial::from_bytes(
        &fs::read(server_root.join(SERVER_SIGNING_MATERIAL_FILE)).unwrap(),
    )
    .unwrap();
    let signing_key = SigningKeyHandle::from_secret_bytes(
        active_runtime.unseal_material(&signing_material).unwrap(),
    )
    .unwrap();
    let membership_store = PostgresMembershipStore::new(catalog.connect(&target).unwrap());
    membership_store
        .ensure_owner_principal(&initialized.workspace.workspace_id, 3_100)
        .unwrap();
    let membership_service = ServerMembershipService::new(&membership_store, &signing_key);
    let session_store = PostgresSessionStore::new(catalog.connect(&target).unwrap());
    let registration_store = PostgresRegistrationStore::new(catalog.connect(&target).unwrap());
    let mut fields = default_server_registration_fields();
    fields.push(ServerRegistrationFieldDefinition {
        field_id: CUSTOM_REGISTRATION_FIELD_ID.into(),
        title: "Test field".into(),
        description: "Test fixture field".into(),
        required: true,
        input_kind: ServerRegistrationFieldInputKind::ShortText,
        sort_order: 30,
    });
    let password_disabled = registration_store
        .configure_registration_policy(&ServerRegistrationPolicyUpdateRequest {
            workspace_id: initialized.workspace.workspace_id.clone(),
            actor_person_id: unlocked.identity().person_id().as_str().into(),
            actor_device_id: device.license().device_id().as_str().into(),
            expected_revision: 1,
            password_required: false,
            fields,
            updated_at_unix_ms: 3_200,
        })
        .unwrap();
    let beichen_page_store =
        PostgresServerWorkspacePageStore::new(catalog.connect(&target).unwrap());
    let mut schema_client = catalog.connect(&target).unwrap();

    // Account authority is the stable server member, while signed audit actors stay native.
    let account_identity_password =
        SecretInput::from_utf8("account integration identity password".into()).unwrap();
    let mut account_identity_creation = identity_service
        .create_at_path(
            &root.join("account-a.yid"),
            "account-native-a",
            "Account A",
            &account_identity_password,
            17_000,
        )
        .unwrap();
    account_identity_creation.confirm_backup();
    let account_identity_a = account_identity_creation.into_unlocked().unwrap();
    let mut other_identity_creation = identity_service
        .create_at_path(
            &root.join("account-b.yid"),
            "account-native-b",
            "Account B",
            &account_identity_password,
            17_100,
        )
        .unwrap();
    other_identity_creation.confirm_backup();
    let account_identity_b = other_identity_creation.into_unlocked().unwrap();
    let account_device_a = device_service
        .register_current_device(
            &root.join("account-a.ydevice"),
            &account_identity_a,
            "Account device A",
            DeviceType::Desktop,
            18_000,
        )
        .unwrap();
    let account_device_b = device_service
        .register_current_device(
            &root.join("account-b.ydevice"),
            &account_identity_b,
            "Account device B",
            DeviceType::Laptop,
            18_100,
        )
        .unwrap();
    let accounts =
        yichen_server::PostgresServerAccountStore::new(catalog.connect(&target).unwrap());
    let account_limiter = RegistrationRateLimiter::default();
    let account_gateway = ServerRegistrationGateway::new(&registration_store, &account_limiter);
    let account_registration = yichen_contracts::ServerAccountRegistration {
        account_name: "shared-account".into(),
        password: yichen_contracts::RemoteRegistrationSecret::new("account-password-123").unwrap(),
    };
    let account_application = bind_account_application(
        registration_application(
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_a,
            &account_device_a,
            password_disabled.revision,
            "31".repeat(16),
            20_000..500_000,
        ),
        &account_identity_a,
        &account_registration.account_name,
    );
    let renamed_registration = yichen_contracts::ServerAccountRegistration {
        account_name: "renamed-account".into(),
        password: account_registration.password.clone(),
    };
    assert_eq!(
        account_gateway
            .submit_with_account(
                "account-renamed-signature",
                None,
                &account_application,
                &renamed_registration,
                20_050
            )
            .unwrap_err()
            .kind(),
        yichen_server::ServerRegistrationErrorKind::ApplicationInvalid
    );
    let account_submission = account_gateway
        .submit_with_account(
            "account-registration-a",
            None,
            &account_application,
            &account_registration,
            20_100,
        )
        .unwrap();
    let pending_grant = account_submission.account_grant.clone().unwrap();
    let pending_auth = yichen_contracts::ServerAccountAuthentication::Refresh {
        member_id: pending_grant.member_id.clone(),
        grant_id: pending_grant.grant_id.clone(),
        secret: pending_grant.secret.clone(),
    };
    assert_eq!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_a,
            &account_device_a,
            &pending_auth,
            20_200
        )
        .unwrap_err()
        .kind(),
        yichen_server::ServerAccountErrorKind::PendingReview
    );
    let approved_account_card = membership_service
        .approve(&ServerMemberReviewRequest {
            application_id: account_submission.application_id.clone().unwrap(),
            reviewer_person_id: unlocked.identity().person_id().as_str().into(),
            reviewer_device_id: device.license().device_id().as_str().into(),
            approve: true,
            primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.into(),
            group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.into()],
            decided_at_unix_ms: 21_000,
            member_card_expires_at_unix_ms: 10_000_000,
        })
        .unwrap();
    assert_eq!(
        approved_account_card.claims.member_id,
        pending_grant.member_id
    );
    assert!(approved_account_card.claims.account_authorization.is_some());
    let (_, session_a) = account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_a,
        &account_device_a,
        &pending_auth,
        21_100,
    )
    .unwrap();
    assert!(
        membership_service
            .load_or_reissue_member_card(
                &initialized.workspace.workspace_id,
                account_identity_a.identity().person_id().as_str(),
                account_device_a.license().device_id().as_str(),
                21_200,
                10_000_000
            )
            .is_err(),
        "native identity cannot bypass account grants"
    );
    assert_eq!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_b,
            &account_device_b,
            &pending_auth,
            21_300
        )
        .unwrap_err()
        .kind(),
        yichen_server::ServerAccountErrorKind::CredentialsRejected,
        "stolen grant cannot cross signed devices or people"
    );
    let password_auth = yichen_contracts::ServerAccountAuthentication::Password {
        account_name: account_registration.account_name.clone(),
        password: account_registration.password.clone(),
    };
    let (login_b, session_b) = account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_b,
        &account_device_b,
        &password_auth,
        22_000,
    )
    .unwrap();
    assert_eq!(session_b.member_id, session_a.member_id);
    assert_ne!(session_b.person_id, session_a.person_id);
    assert_eq!(
        login_b.member_card.claims.person_id,
        account_identity_b.identity().person_id().as_str()
    );
    beichen_page_store
        .page_for_session(&ServerWorkspacePageRequest {
            workspace_id: session_b.workspace_id.clone(),
            session_id: session_b.session_id.clone(),
            member_id: session_b.member_id.clone(),
            session_policy_generation: session_b.policy_generation,
        })
        .expect("second native actor can read the same member workspace");
    session_store
        .record_successful_interaction(&session_b.session_id, 22_100)
        .unwrap();
    let grant_b = login_b.grant.unwrap();
    let stored_device_kind: String = schema_client.query_one("SELECT device_type FROM yichen_server.member_devices WHERE member_id=$1 AND device_id=$2", &[&session_b.member_id,&account_device_b.license().device_id().as_str()]).unwrap().get(0);
    assert_eq!(
        stored_device_kind, "laptop",
        "signed license metadata is not replaced by a desktop placeholder"
    );
    let refresh_b = yichen_contracts::ServerAccountAuthentication::Refresh {
        member_id: grant_b.member_id.clone(),
        grant_id: grant_b.grant_id.clone(),
        secret: grant_b.secret.clone(),
    };
    accounts
        .manage(
            &session_b,
            &yichen_contracts::ServerAccountManagementRequest::Logout { all_devices: false },
            22_200,
        )
        .unwrap();
    assert!(
        session_store
            .refresh_session(&session_b.session_id, 22_300)
            .is_err()
    );
    assert!(
        session_store
            .refresh_session(&session_a.session_id, 22_300)
            .is_ok(),
        "current-device logout must preserve other devices"
    );
    assert!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_b,
            &account_device_b,
            &refresh_b,
            22_400
        )
        .is_err()
    );
    let (_, relogged_b) = account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_b,
        &account_device_b,
        &password_auth,
        23_000,
    )
    .unwrap();
    assert!(
        session_store
            .verify_member_device_policy(
                &login_b.member_card,
                account_device_b.license().device_id().as_str()
            )
            .is_err(),
        "re-login cannot resurrect a logged-out card"
    );
    let changed_password =
        yichen_contracts::RemoteRegistrationSecret::new("changed-account-password-456").unwrap();
    accounts
        .manage(
            &relogged_b,
            &yichen_contracts::ServerAccountManagementRequest::ChangePassword {
                current_password: account_registration.password.clone(),
                new_password: changed_password.clone(),
            },
            23_100,
        )
        .unwrap();
    assert!(
        session_store
            .refresh_session(&session_a.session_id, 23_200)
            .is_err()
    );
    assert!(
        session_store
            .refresh_session(&relogged_b.session_id, 23_200)
            .is_err()
    );
    assert!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_a,
            &account_device_a,
            &pending_auth,
            23_300
        )
        .is_err()
    );
    assert!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_b,
            &account_device_b,
            &password_auth,
            23_400
        )
        .is_err()
    );
    let changed_auth = yichen_contracts::ServerAccountAuthentication::Password {
        account_name: account_registration.account_name.clone(),
        password: changed_password.clone(),
    };
    let (changed_login, changed_session) = account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_b,
        &account_device_b,
        &changed_auth,
        24_000,
    )
    .unwrap();
    assert_eq!(
        changed_login.grant.as_ref().unwrap().credential_generation,
        2
    );
    assert_eq!(
        accounts
            .owner_reset_password(
                &initialized.workspace.workspace_id,
                account_identity_a.identity().person_id().as_str(),
                account_device_a.license().device_id().as_str(),
                &session_a.member_id,
                &account_registration.password,
                24_100
            )
            .unwrap_err()
            .kind(),
        yichen_server::ServerAccountErrorKind::OwnerRequired
    );
    accounts
        .owner_reset_password(
            &initialized.workspace.workspace_id,
            unlocked.identity().person_id().as_str(),
            device.license().device_id().as_str(),
            &session_a.member_id,
            &account_registration.password,
            24_200,
        )
        .unwrap();
    assert!(
        session_store
            .refresh_session(&changed_session.session_id, 24_300)
            .is_err()
    );
    let (reset_login, reset_session) = account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_a,
        &account_device_a,
        &password_auth,
        25_000,
    )
    .unwrap();
    let reset_grant = reset_login.grant.unwrap();
    assert_eq!(reset_grant.credential_generation, 3);
    schema_client
        .execute(
            "UPDATE yichen_server.account_grants SET expires_at_unix_ms=26000 WHERE grant_id=$1",
            &[&reset_grant.grant_id],
        )
        .unwrap();
    assert_eq!(
        session_store
            .refresh_session(&reset_session.session_id, 26_000)
            .unwrap_err()
            .kind(),
        ServerSessionErrorKind::MemberPolicyRejected,
        "session refresh checks current grant expiry, not its previous last-seen timestamp"
    );
    // The same native identity may create another independently reviewed account.
    let second_account_registration = yichen_contracts::ServerAccountRegistration {
        account_name: "second-account".into(),
        password: account_registration.password.clone(),
    };
    let second_account_application = bind_account_application(
        registration_application(
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_a,
            &account_device_a,
            password_disabled.revision,
            "32".repeat(16),
            27_000..500_000,
        ),
        &account_identity_a,
        &second_account_registration.account_name,
    );
    let second_account_submission = account_gateway
        .submit_with_account(
            "account-registration-second",
            None,
            &second_account_application,
            &second_account_registration,
            27_100,
        )
        .unwrap();
    let second_account_card = membership_service
        .approve(&ServerMemberReviewRequest {
            application_id: second_account_submission.application_id.unwrap(),
            reviewer_person_id: unlocked.identity().person_id().as_str().into(),
            reviewer_device_id: device.license().device_id().as_str().into(),
            approve: true,
            primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.into(),
            group_ids: vec![SERVER_POLICY_DEFAULT_GROUP_ID.into()],
            decided_at_unix_ms: 27_200,
            member_card_expires_at_unix_ms: 10_000_000,
        })
        .unwrap();
    assert_ne!(second_account_card.claims.member_id, session_a.member_id);
    let duplicate_name_application = bind_account_application(
        registration_application(
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_b,
            &account_device_b,
            password_disabled.revision,
            "33".repeat(16),
            28_000..500_000,
        ),
        &account_identity_b,
        &account_registration.account_name,
    );
    assert_eq!(
        account_gateway
            .submit_with_account(
                "account-duplicate-name",
                None,
                &duplicate_name_application,
                &account_registration,
                28_100
            )
            .unwrap_err()
            .kind(),
        yichen_server::ServerRegistrationErrorKind::AccountNameUnavailable
    );
    let rejected_registration = yichen_contracts::ServerAccountRegistration {
        account_name: "rejected-account".into(),
        password: account_registration.password.clone(),
    };
    let rejected_application = bind_account_application(
        duplicate_name_application.clone(),
        &account_identity_b,
        &rejected_registration.account_name,
    );
    let rejected_submission = account_gateway
        .submit_with_account(
            "account-reject",
            None,
            &rejected_application,
            &rejected_registration,
            28_200,
        )
        .unwrap();
    membership_service
        .reject(&ServerMemberReviewRequest {
            application_id: rejected_submission.application_id.unwrap(),
            reviewer_person_id: unlocked.identity().person_id().as_str().into(),
            reviewer_device_id: device.license().device_id().as_str().into(),
            approve: false,
            primary_role_id: yichen_contracts::SERVER_ROLE_MEMBER_ID.into(),
            group_ids: Vec::new(),
            decided_at_unix_ms: 28_300,
            member_card_expires_at_unix_ms: 0,
        })
        .unwrap();
    account_gateway
        .submit_with_account(
            "account-reregister-rejected-name",
            None,
            &rejected_application,
            &rejected_registration,
            28_400,
        )
        .expect("rejection releases the reserved name atomically");
    let plain_password_answers: i64 = schema_client.query_one("SELECT count(*) FROM yichen_server.registration_application_answers WHERE answer_text=$1 OR field_id IN ('password','account_password')", &[&account_registration.password.expose()]).unwrap().get(0);
    assert_eq!(
        plain_password_answers, 0,
        "passwords never enter generic profile answers"
    );
    let (logout_all_login, logout_all_session) = account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_b,
        &account_device_b,
        &password_auth,
        28_500,
    )
    .unwrap();
    let logout_all_grant = logout_all_login.grant.unwrap();
    accounts
        .manage(
            &logout_all_session,
            &yichen_contracts::ServerAccountManagementRequest::Logout { all_devices: true },
            28_600,
        )
        .unwrap();
    let generation_after_logout: i64 = schema_client
        .query_one(
            "SELECT credential_generation FROM yichen_server.accounts WHERE member_id=$1",
            &[&session_a.member_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        generation_after_logout, 4,
        "all-device logout fences in-flight password verifications by generation"
    );
    let logout_all_refresh = yichen_contracts::ServerAccountAuthentication::Refresh {
        member_id: logout_all_grant.member_id,
        grant_id: logout_all_grant.grant_id,
        secret: logout_all_grant.secret,
    };
    assert!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_b,
            &account_device_b,
            &logout_all_refresh,
            28_700
        )
        .is_err()
    );
    account_test_login(
        &accounts,
        &session_store,
        &signing_key,
        &initialized.workspace.server_id,
        &initialized.workspace.workspace_id,
        &account_identity_b,
        &account_device_b,
        &password_auth,
        28_800,
    )
    .expect("password remains usable after all-device logout");
    membership_service
        .revoke_member_device(
            &initialized.workspace.workspace_id,
            &session_a.member_id,
            account_device_a.license().device_id().as_str(),
            29_000,
        )
        .unwrap();
    assert_eq!(
        account_test_login(
            &accounts,
            &session_store,
            &signing_key,
            &initialized.workspace.server_id,
            &initialized.workspace.workspace_id,
            &account_identity_a,
            &account_device_a,
            &password_auth,
            29_100
        )
        .unwrap_err()
        .kind(),
        yichen_server::ServerAccountErrorKind::CredentialsRejected,
        "password login cannot undo an administrator device revocation"
    );

    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

fn registration_application(
    server_id: &str,
    workspace_id: &str,
    identity: &UnlockedFormalIdentity,
    device: &RegisteredDevice,
    registration_policy_revision: u64,
    application_nonce: String,
    validity_unix_ms: std::ops::Range<u64>,
) -> ServerRegistrationApplication {
    let claims = ServerRegistrationApplicationClaims {
        account_name: None,
        schema_version: SERVER_REGISTRATION_SCHEMA_VERSION,
        application_nonce,
        server_id: server_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        person_id: identity.identity().person_id().as_str().to_owned(),
        identity_public_key: hex(identity.identity().identity_public_key().as_bytes()),
        display_name: identity.identity().display_name().to_owned(),
        device_id: device.license().device_id().as_str().to_owned(),
        device_public_key: hex(device.license().device_public_key().as_bytes()),
        device_name: device.license().device_name().to_owned(),
        device_type: match device.license().device_type() {
            DeviceType::Desktop => ServerRegistrationDeviceType::Desktop,
            DeviceType::Laptop => ServerRegistrationDeviceType::Laptop,
            DeviceType::Phone => ServerRegistrationDeviceType::Phone,
            DeviceType::Tablet => ServerRegistrationDeviceType::Tablet,
            DeviceType::Server => ServerRegistrationDeviceType::Server,
        },
        device_license_base64: Base64UrlUnpadded::encode_string(
            &device.license().to_bytes().expect("device license bytes"),
        ),
        client_note: Some("real PostgreSQL integration test".to_owned()),
        registration_policy_revision: Some(registration_policy_revision),
        answers: vec![
            ServerRegistrationAnswer {
                field_id: SERVER_REGISTRATION_REASON_FIELD_ID.to_owned(),
                value: "Integration test membership request".to_owned(),
            },
            ServerRegistrationAnswer {
                field_id: CUSTOM_REGISTRATION_FIELD_ID.to_owned(),
                value: "Test User".to_owned(),
            },
            ServerRegistrationAnswer {
                field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.to_owned(),
                value: identity.identity().display_name().to_owned(),
            },
        ],
        submitted_at_unix_ms: validity_unix_ms.start,
        expires_at_unix_ms: validity_unix_ms.end,
    };
    let signature = identity.sign_root(
        &SignatureDomain::new("server.registration").expect("registration domain"),
        &serde_json::to_vec(&claims).expect("registration claims"),
    );
    ServerRegistrationApplication {
        claims,
        signature: hex(signature.as_bytes()),
    }
}

fn bind_account_application(
    mut application: ServerRegistrationApplication,
    identity: &UnlockedFormalIdentity,
    name: &str,
) -> ServerRegistrationApplication {
    application.claims.account_name = Some(name.to_owned());
    application.signature = hex(identity
        .sign_root(
            &SignatureDomain::new("server.registration").unwrap(),
            &serde_json::to_vec(&application.claims).unwrap(),
        )
        .as_bytes());
    application
}

fn account_test_login(
    accounts: &yichen_server::PostgresServerAccountStore,
    sessions: &PostgresSessionStore,
    signing_key: &SigningKeyHandle,
    server_id: &str,
    workspace_id: &str,
    identity: &UnlockedFormalIdentity,
    device: &RegisteredDevice,
    authentication: &yichen_contracts::ServerAccountAuthentication,
    now: u64,
) -> Result<
    (
        yichen_server::ServerAccountLogin,
        yichen_contracts::ServerSessionEstablished,
    ),
    yichen_server::ServerAccountError,
> {
    let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT,
        trace: TraceContext::root(format!("{sequence:032x}"), format!("{sequence:016x}")).unwrap(),
        handshake_id: format!("{sequence:032x}"),
        target_workspace_id: workspace_id.into(),
        person_id: identity.identity().person_id().as_str().into(),
        device_id: device.license().device_id().as_str().into(),
        intent: RemoteHandshakeIntent::MemberAuthentication,
        requested_capabilities: vec!["workspace.page.read".into()],
        client_nonce: format!("{sequence:064x}"),
        client_time_unix_ms: now,
    };
    let mut challenges = RemoteChallengeService::new();
    let challenge = challenges
        .issue(&hello, server_id, workspace_id, now, 30_000)
        .unwrap();
    let proof = create_device_challenge_proof(&hello, &challenge, device, now).unwrap();
    let mut service = ServerSessionService::new(sessions, &mut challenges);
    let verified = service
        .verify_handshake(&hello, &challenge, &proof, device.license(), now)
        .unwrap();
    let login = accounts.authenticate(&verified, authentication, signing_key, now)?;
    let session = service
        .establish_verified(verified, &login.member_card, now)
        .expect("verified account session");
    Ok((login, session))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
