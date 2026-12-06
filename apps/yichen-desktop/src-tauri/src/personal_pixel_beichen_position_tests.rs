use super::*;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use yichen_contracts::{
    IdempotencyContext, PdiHostSourceRefV1, PdiSoftwareSourceRefV1,
    ServerPixelRoomBeichenPlacementIntent as Intent,
    ServerPixelRoomPresenceListRequest, ServerPixelRoomSessionRequest,
    ServerPixelRoomWorldActorKind as Kind, ServerPixelRoomWorldCharacterAction as Action,
    ServerPixelRoomWorldDirection as Direction, ServerPixelRoomWorldPoint as Point,
    ServerPixelRoomWorldPose as Pose, ServerPixelRoomWorldPresenceUpdateRequest,
    WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_server::{
    PixelRoomBeichenReservationError, PixelRoomPublishedWorld, PostgresMembershipStore,
    PostgresPixelRoomStore, PostgresServerStore, PostgresSessionStore, ServerOwnerRecord,
    ServerPixelRoomErrorKind, ServerWorkspaceRecord, ServerWorkspaceState,
    initial_pixel_room_beichen_position, server_migration_set,
};

const NOW: u64 = 1_900_000_000_000;
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

struct Fixture {
    source: Source,
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let temp = std::env::temp_dir().canonicalize().expect("temporary root");
        let root = temp.join(format!(
            "yichen-beichen-position-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("isolated root");
        Self {
            source: Source {
                owner_id: "a".repeat(64),
                owner_name: "Source A".into(),
                workspace_id: "b".repeat(32),
                directory: root.join("pixel-room"),
            },
            root,
        }
    }
    fn world(&self) -> Value {
        default_world(&self.source).expect("same owner preset")
    }
    fn command(
        &self,
        presence: &ServerPixelRoomWorldPresenceDraft,
        now: u64,
    ) -> WorkspaceRemoteCapabilityInvokeRequest {
        command_request(&self.source, presence, now)
    }
    fn snapshot(&self) -> PixelRoomPublishedWorld {
        publication::load_publication(&self.source)
            .expect("native SQLite reader")
            .world
            .clone()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        assert_eq!(
            self.root.parent(),
            Some(
                std::env::temp_dir()
                    .canonicalize()
                    .expect("temp root")
                    .as_path()
            )
        );
        assert!(
            self.root
                .file_name()
                .expect("owned name")
                .to_string_lossy()
                .starts_with("yichen-beichen-position-")
        );
        if std::thread::panicking() {
            eprintln!("preserved failed owned position fixture: {}", self.root.display());
            return;
        }
        fs::remove_dir_all(&self.root).expect("remove own fixture only");
    }
}

fn personal_source_row(
    source: &Source, host: &PdiHostSourceRefV1, software: &PdiSoftwareSourceRefV1, actor: &str,
) -> Result<(String, u64, u64), &'static str> {
    let connection = publication::existing_published_store(&source.directory)?
        .ok_or("pixel_room.published_source_unavailable")?;
    connection.query_row("SELECT presence_json,revision,updated_ms FROM personal_beichen_placements WHERE host_person=?1 AND host_device=?2 AND host_workspace=?3 AND source_person=?4 AND source_device=?5 AND source_workspace=?6 AND software=?7 AND actor=?8",
        params![host.person_id, host.device_id, host.source_workspace_id, software.person_id,
            software.device_id, software.source_workspace_id, software.software_id, actor],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).map_err(db_error)
}
fn command_request(
    source: &Source,
    presence: &ServerPixelRoomWorldPresenceDraft,
    key: u64,
) -> WorkspaceRemoteCapabilityInvokeRequest {
    let mutation = format!("{key:032x}");
    WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: source.workspace_id.clone(),
        content_id: "system.pixel_room".into(),
        action: "pixel_room.beichen_position_command".into(),
        effect: RemoteRequestEffect::Mutation,
        idempotency_key: Some(mutation.clone()),
        arguments: json!({"mutation_id":mutation,"presence":presence}),
    }
}
fn invoke_command(
    source: &Source,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    now: u64,
) -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    invoke_source(source, request, Value::Null, now)
}
fn free_position(world: &Value, occupied: &[Point]) -> ServerPixelRoomWorldPresenceDraft {
    let map = &world["maps"][0];
    for row in 0..map["rows"].as_u64().expect("rows") as u16 {
        for column in 0..map["columns"].as_u64().expect("columns") as u16 {
            let draft = ServerPixelRoomWorldPresenceDraft {
                map_id: map["id"].as_str().expect("map").into(),
                position: Point { column, row },
                pose: Pose::Standing,
                direction: Some(Direction::Down),
                action: Some(Action::Idle),
                status_text: String::new(),
                furniture_instance_id: None,
                use_point_id: None,
                ttl_ms: 600_000,
            };
            if !occupied.contains(&draft.position)
                && validate_pixel_room_beichen_position(world, &draft).is_ok()
            {
                return draft;
            }
        }
    }
    panic!("normal room has an empty ground tile");
}
fn seat_position(world: &Value) -> ServerPixelRoomWorldPresenceDraft {
    let map = &world["maps"][0];
    for furniture in map["furniture"].as_array().expect("furniture") {
        let definition = world["furnitureDefinitions"]
            .as_array()
            .expect("definitions")
            .iter()
            .find(|definition| definition["id"] == furniture["definitionId"])
            .expect("definition");
        if definition["capacity"].as_u64() != Some(1) {
            continue;
        }
        for point in definition["usePoints"].as_array().expect("points") {
            for row in 0..map["rows"].as_u64().expect("rows") as u16 {
                for column in 0..map["columns"].as_u64().expect("columns") as u16 {
                    let draft = ServerPixelRoomWorldPresenceDraft {
                        map_id: map["id"].as_str().expect("map").into(),
                        position: Point { column, row },
                        pose: Pose::Sitting,
                        direction: Some(Direction::Down),
                        action: Some(Action::Sit),
                        status_text: String::new(),
                        furniture_instance_id: Some(furniture["id"].as_str().expect("id").into()),
                        use_point_id: Some(point["id"].as_str().expect("point").into()),
                        ttl_ms: 600_000,
                    };
                    if validate_pixel_room_beichen_position(world, &draft).is_ok() {
                        return draft;
                    }
                }
            }
        }
    }
    panic!("normal room has a sittable one-person stool");
}
fn write_native(
    source: &Source,
    presence: &ServerPixelRoomWorldPresenceDraft,
    key: u64,
    now: u64,
) -> Result<Value, &'static str> {
    invoke_command(source, &command_request(source, presence, key), now).map(|(data, _)| data)
}

#[test]
fn reading_initial_position_is_readonly_adjacent_and_does_not_create_storage() {
    let fixture = Fixture::new();
    let first = read(&fixture.source).expect("default position");
    assert!(!fixture.source.directory.exists());
    assert_eq!(
        first,
        read(&fixture.source).expect("stable default position")
    );
    assert_eq!(first["position"]["updated_at_unix_ms"], 0);
    assert_ne!(
        first["position"]["presence"]["position"],
        fixture.world()["maps"][0]["entry"]
    );
    assert_eq!(fixture.snapshot().revision(), 0);
}

#[test]
fn initial_position_prefers_free_ground_and_overlaps_only_when_crowded() {
    let fixture = Fixture::new();
    let world = fixture.world();
    let map = &world["maps"][0];
    let map_id = map["id"].as_str().expect("map");
    let origin: Point = serde_json::from_value(map["entry"].clone()).expect("entry");
    let first = initial_pixel_room_beichen_position(&world, map_id, origin, &[])
        .expect("legal adjacent ground");
    assert_ne!(first.position, origin);
    let occupied = vec![(map_id.to_owned(), first.position)];
    let next = initial_pixel_room_beichen_position(&world, map_id, origin, &occupied)
        .expect("another empty ground tile");
    assert_ne!(next.position, first.position, "empty tiles retain priority");
    let other_map = vec![("unrelated-map".to_owned(), first.position)];
    assert_eq!(
        initial_pixel_room_beichen_position(&world, map_id, origin, &other_map)
            .expect("occupancy is map-scoped"),
        first
    );
    let occupied = (0..map["rows"].as_u64().expect("rows") as u16)
        .flat_map(|row| {
            (0..map["columns"].as_u64().expect("columns") as u16)
                .map(move |column| (map_id.to_owned(), Point { column, row }))
        })
        .collect::<Vec<_>>();
    let overlapping = initial_pixel_room_beichen_position(&world, map_id, origin, &occupied)
        .expect("crowded entry still displays the companion");
    assert_eq!(overlapping, first, "no invented room or furniture recovery");
    validate_pixel_room_beichen_position(&world, &overlapping).expect("legal overlap");
    assert!(!fixture.source.directory.exists());
}

#[test]
fn initial_overlap_fallback_requires_legal_nonportal_ground_in_the_requested_map() {
    let fixture = Fixture::new();
    let mut world = fixture.world();
    let map_id = world["maps"][0]["id"].as_str().expect("map").to_owned();
    let origin: Point = serde_json::from_value(world["maps"][0]["entry"].clone()).expect("entry");
    let columns = world["maps"][0]["columns"].as_u64().expect("columns") as usize;
    world["maps"][0]["furniture"] = json!([]);
    world["maps"][0]["portals"] = json!([]);
    for tile in world["maps"][0]["tiles"].as_array_mut().expect("tiles") {
        tile["walkableOverride"] = json!(false);
    }
    let index = usize::from(origin.row) * columns + usize::from(origin.column);
    world["maps"][0]["tiles"][index]["walkableOverride"] = json!(true);
    let occupied = vec![(map_id.clone(), origin)];
    let fallback = initial_pixel_room_beichen_position(&world, &map_id, origin, &occupied)
        .expect("the entry is the only legal ground");
    assert_eq!(fallback.position, origin);
    validate_pixel_room_beichen_position(&world, &fallback).expect("legal entry overlap");
    world["maps"][0]["tiles"][index]["walkableOverride"] = json!(false);
    assert_eq!(
        initial_pixel_room_beichen_position(&world, &map_id, origin, &occupied)
            .expect_err("overlap cannot create a legal tile")
            .kind(),
        ServerPixelRoomErrorKind::FurnitureOccupied
    );
    world["maps"][0]["tiles"][index]["walkableOverride"] = json!(true);
    world["maps"][0]["portals"] = json!([{"position":origin}]);
    assert!(initial_pixel_room_beichen_position(&world, &map_id, origin, &occupied).is_err());
    assert_eq!(
        initial_pixel_room_beichen_position(&world, "missing-map", origin, &occupied)
            .expect_err("no invented replacement map")
            .kind(),
        ServerPixelRoomErrorKind::NotFound
    );
    assert!(!fixture.source.directory.exists());
}

#[test]
fn position_command_upgrades_v3_additively_and_replays_without_world_changes() {
    let fixture = Fixture::new();
    let world = fixture.world();
    let store = open_store(&fixture.source.directory).expect("store");
    store
        .execute(
            "INSERT INTO documents VALUES('published',0,?1)",
            params![world.to_string()],
        )
        .expect("published source");
    store
        .execute(
            "INSERT INTO documents VALUES('draft',1,?1)",
            params![world.to_string()],
        )
        .expect("private draft");
    shared::restore_schema4_fixture(&store);
    store
        .execute_batch("DROP TABLE beichen_placement; PRAGMA user_version=3;")
        .expect("legacy v3");
    assert_eq!(
        read(&fixture.source).expect("legacy readonly")["position"]["updated_at_unix_ms"],
        0
    );
    assert_eq!(
        store
            .query_row::<u32, _, _>("PRAGMA user_version", [], |row| row.get(0))
            .expect("version"),
        3
    );
    let draft = seat_position(&world);
    let request = fixture.command(&draft, 41);
    let first = invoke_command(&fixture.source, &request, NOW).expect("explicit command");
    assert_eq!(first.1, Some(IdempotencyResultOrigin::Executed));
    assert_eq!(
        invoke_command(&fixture.source, &request, NOW + 1)
            .expect("idempotent replay")
            .1,
        Some(IdempotencyResultOrigin::Reused)
    );
    assert_eq!(
        read(&fixture.source).expect("fixed placement")["position"]["presence"],
        serde_json::to_value(&draft).expect("draft")
    );
    assert_eq!(
        store
            .query_row::<u32, _, _>("PRAGMA user_version", [], |row| row.get(0))
            .expect("version"),
        6
    );
    let documents: Vec<(String, u64, String)> = store
        .prepare("SELECT channel,revision,world_json FROM documents ORDER BY channel")
        .expect("documents")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("documents")
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        documents,
        vec![
            ("draft".into(), 1, world.to_string()),
            ("published".into(), 0, world.to_string())
        ]
    );
    assert_eq!(fixture.snapshot().revision(), 0);
}

#[test]
fn commands_reject_foreign_actor_fields_invalid_targets_and_future_stores() {
    let fixture = Fixture::new();
    let draft = free_position(&fixture.world(), &[]);
    let mut request = fixture.command(&draft, 42);
    request.arguments["actor_id"] = json!("beichen:foreign");
    assert!(invoke_command(&fixture.source, &request, NOW).is_err());
    request
        .arguments
        .as_object_mut()
        .expect("arguments")
        .remove("actor_id");
    request.arguments["presence"]["position"]["column"] = json!(63);
    assert!(invoke_command(&fixture.source, &request, NOW).is_err());
    request = fixture.command(&draft, 43);
    request.workspace_id = "f".repeat(32);
    assert!(invoke_command(&fixture.source, &request, NOW).is_err());
    let store = open_store(&fixture.source.directory).expect("store");
    store
        .execute_batch("PRAGMA user_version=7;")
        .expect("future version");
    assert_eq!(
        read(&fixture.source).expect_err("future readonly denied"),
        "pixel_room.future_version"
    );
    assert_eq!(
        invoke_command(&fixture.source, &fixture.command(&draft, 44), NOW)
            .expect_err("future mutation denied"),
        "pixel_room.future_version"
    );
}

#[test]
fn removed_furniture_recovers_on_the_same_map_without_mutating_anchor_or_documents() {
    let fixture = Fixture::new();
    let mut world = fixture.world();
    let draft = seat_position(&world);
    write_native(&fixture.source, &draft, 51, NOW).expect("sit");
    world["maps"][0]["furniture"]
        .as_array_mut()
        .expect("furniture")
        .retain(|furniture| {
            furniture["id"] != draft.furniture_instance_id.as_deref().expect("seat")
        });
    let store = open_store(&fixture.source.directory).expect("store");
    store
        .execute(
            "INSERT INTO documents VALUES('published',0,?1)",
            params![world.to_string()],
        )
        .expect("published furniture removal");
    let response = read(&fixture.source).expect("same-map existing recovery");
    assert_eq!(response["position"]["presence"]["map_id"], draft.map_id);
    assert_eq!(response["position"]["presence"]["pose"], "standing");
    assert!(response["position"]["presence"]["furniture_instance_id"].is_null());
    assert_eq!(
        stored_position(Some(&store))
            .expect("stored anchor")
            .expect("anchor")
            .0,
        draft
    );
    assert_eq!(fixture.snapshot().revision(), 0);
}

#[test]
fn sitting_respects_instance_actions_override_and_existing_point_binding() {
    let fixture = Fixture::new();
    let mut world = fixture.world();
    let seat = seat_position(&world);
    let furniture = world["maps"][0]["furniture"]
        .as_array_mut()
        .expect("furniture")
        .iter_mut()
        .find(|item| item["id"] == seat.furniture_instance_id.as_deref().expect("seat"))
        .expect("seat");
    furniture["actions"] = json!([]);
    assert!(
        validate_pixel_room_beichen_position(&world, &seat).is_err(),
        "explicit empty override disables sitting"
    );
    let furniture = world["maps"][0]["furniture"]
        .as_array_mut()
        .expect("furniture")
        .iter_mut()
        .find(|item| item["id"] == seat.furniture_instance_id.as_deref().expect("seat"))
        .expect("seat");
    furniture["actions"] = Value::Null;
    assert!(
        validate_pixel_room_beichen_position(&world, &seat).is_ok(),
        "null inherits definition actions"
    );
    let furniture = world["maps"][0]["furniture"]
        .as_array_mut()
        .expect("furniture")
        .iter_mut()
        .find(|item| item["id"] == seat.furniture_instance_id.as_deref().expect("seat"))
        .expect("seat");
    furniture["actions"] = json!([{"characterAction":"sit","usePointIds":["different-point"]}]);
    assert!(
        validate_pixel_room_beichen_position(&world, &seat).is_err(),
        "action only grants its bound points"
    );
}

#[test]
fn guarded_revision_change_rolls_back_and_completed_replay_preserves_the_later_anchor() {
    let fixture = Fixture::new();
    let mut world = fixture.world();
    let seat = seat_position(&world);
    let request = fixture.command(&seat, 61);
    let first =
        invoke_source_with_position_revision(&fixture.source, &request, Value::Null, NOW, Some(0))
            .expect("first native command")
            .0;
    let standing = free_position(&world, &[seat.position]);
    write_native(&fixture.source, &standing, 62, NOW + 1).expect("later anchor");
    let store = open_store(&fixture.source.directory).expect("store");
    world["revision"] = json!(1);
    store
        .execute(
            "INSERT INTO documents VALUES('published',1,?1)",
            [world.to_string()],
        )
        .expect("concurrent published revision");
    assert_eq!(
        position_replay(&fixture.source, &request, NOW + 2).expect("readonly completed replay"),
        Some(first.clone())
    );
    assert_eq!(
        invoke_source_with_position_revision(
            &fixture.source,
            &request,
            Value::Null,
            NOW + 2,
            Some(0),
        )
        .expect("replay precedes revision fence"),
        (first, Some(IdempotencyResultOrigin::Reused))
    );
    let newer = fixture.command(&seat, 63);
    assert_eq!(
        invoke_source_with_position_revision(
            &fixture.source,
            &newer,
            Value::Null,
            NOW + 3,
            Some(0),
        )
        .expect_err("stale capacity snapshot"),
        "pixel_room.revision_conflict"
    );
    assert_eq!(
        stored_position(Some(&store))
            .expect("stored")
            .expect("anchor")
            .0,
        standing
    );
    assert!(
        position_replay(&fixture.source, &newer, NOW + 4)
            .expect("failed command has no replay")
            .is_none()
    );
    assert_eq!(fixture.snapshot().revision(), 1);
    store
        .execute(
            "UPDATE documents SET revision=2 WHERE channel='published'",
            [],
        )
        .expect("corrupt header fixture");
    assert_eq!(
        invoke_source_with_position_revision(
            &fixture.source,
            &newer,
            Value::Null,
            NOW + 5,
            Some(2),
        )
        .expect_err("published header must match actual world"),
        "pixel_room.storage_corrupt"
    );
    assert_eq!(
        stored_position(Some(&store))
            .expect("stored")
            .expect("anchor")
            .0,
        standing
    );
}

fn update_request(
    session: &ServerPixelRoomSessionRequest,
    kind: Kind,
    intent: Option<Intent>,
    presence: Option<ServerPixelRoomWorldPresenceDraft>,
    key: u64,
    now: u64,
) -> ServerPixelRoomWorldPresenceUpdateRequest {
    ServerPixelRoomWorldPresenceUpdateRequest {
        session: session.clone(),
        mutation_id: format!("{key:032x}"),
        actor_kind: kind,
        beichen_placement_intent: intent,
        view_id: "7".repeat(32),
        presence,
        updated_at_unix_ms: now,
    }
}
fn update(
    store: &PostgresPixelRoomStore,
    source: &PixelRoomPublishedWorld,
    request: &ServerPixelRoomWorldPresenceUpdateRequest,
) -> Result<bool, yichen_server::ServerPixelRoomError> {
    let grant = IdempotencyContext::new(
        request.mutation_id.clone(),
        format!(
            "{:064x}",
            u128::from_str_radix(&request.mutation_id, 16).expect("key")
        ),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    )
    .expect("grant");
    store
        .published_world_update_presence_idempotent(
            request,
            &grant,
            request.updated_at_unix_ms + 60_000,
            source,
        )
        .map(|(result, _)| result.accepted)
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn real_postgres_owner_sqlite_reservation_serializes_guest_commands_and_reconnects_preserve_anchors() {
    let fixture = Fixture::new();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let cluster = fixture.root.join("cluster");
    let credential = BootstrapCredential::from_secret("g".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().expect("catalog");
        let workspace = "c".repeat(32);
        let database = WorkspaceDatabaseKey::new(workspace.clone()).expect("database key");
        let target = DatabaseTarget::workspace(&database);
        catalog
            .ensure_workspace_database(&database)
            .expect("database");
        let migrations = server_migration_set().expect("migrations");
        let legacy = MigrationSet::new(
            migrations.module().clone(),
            migrations
                .migrations()
                .iter()
                .filter(|migration| migration.version() < 26)
                .cloned()
                .collect(),
        )
        .expect("old schema");
        catalog
            .apply_migrations(&target, &legacy)
            .expect("legacy schema");
        let server_id = "8".repeat(32);
        let device = "1".repeat(32);
        let server = PostgresServerStore::new(catalog.connect(&target).expect("server client"));
        server
            .prepare(
                &ServerWorkspaceRecord {
                    workspace_id: workspace.clone(),
                    server_id: server_id.clone(),
                    display_name: "Beichen fixed-position regression".into(),
                    server_public_key: "d".repeat(64),
                    tls_certificate_sha256: "e".repeat(64),
                    license_expires_at_unix_ms: None,
                    state: ServerWorkspaceState::Provisioning,
                    created_at_unix_ms: NOW,
                    activated_at_unix_ms: None,
                },
                &ServerOwnerRecord {
                    workspace_id: workspace.clone(),
                    person_id: fixture.source.owner_id.clone(),
                    identity_public_key: "f".repeat(64),
                    device_id: device.clone(),
                    device_public_key: "2".repeat(64),
                    bound_at_unix_ms: NOW,
                },
            )
            .expect("prepare");
        server.activate(&workspace, NOW).expect("activate");
        PostgresMembershipStore::new(server.into_client().expect("membership"))
            .ensure_owner_principal(&workspace, NOW)
            .expect("owner principal");
        let sessions = PostgresSessionStore::new(catalog.connect(&target).expect("sessions"));
        let authenticated = sessions
            .establish_owner_local(&workspace, &fixture.source.owner_id, &device, NOW)
            .expect("owner authentication");
        let owner = ServerPixelRoomSessionRequest {
            workspace_id: workspace.clone(),
            session_id: authenticated.session_id.clone(),
            member_id: authenticated.member_id.clone(),
            session_policy_generation: authenticated.policy_generation,
        };
        sessions
            .record_successful_interaction(&owner.session_id, NOW)
            .expect("owner connected");
        let mut client = catalog.connect(&target).expect("controlled fixture");
        let world = fixture.world();
        let initial = fixture
            .snapshot()
            .owner_beichen_position()
            .expect("initial owner position");
        client.execute("INSERT INTO yichen_server.pixel_room_world_presence(workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,updated_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,'beichen',$3,$4,$5,$6,'standing','', $7,$8)",
            &[&workspace,&owner.member_id,&"7".repeat(32),&initial.map_id,&(initial.position.column as i16),&(initial.position.row as i16),&(NOW as i64),&((NOW+60_000) as i64)]).expect("legacy following row");
        catalog
            .apply_migrations(&target, &migrations)
            .expect("additive fixed-position migration");
        let legacy_row=client.query_one("SELECT column_index,row_index,beichen_position_initialized,beichen_position_updated_at_unix_ms FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=$2",&[&workspace,&owner.member_id]).expect("preserved legacy row");
        assert_eq!(legacy_row.get::<_, i16>(0), initial.position.column as i16);
        assert!(!legacy_row.get::<_, bool>(2));
        assert_eq!(legacy_row.get::<_, i64>(3), 0);
        client
            .execute(
                "DELETE FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1",
                &[&workspace],
            )
            .expect("remove isolated legacy fixture");
        let guest = ServerPixelRoomSessionRequest {
            workspace_id: workspace.clone(),
            session_id: "f".repeat(32),
            member_id: "3".repeat(32),
            session_policy_generation: authenticated.policy_generation,
        };
        let guest_device = "6".repeat(32);
        let generation = authenticated.policy_generation as i64;
        client.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Guest B','member','active','[]',$5,$6,$6,'member')",&[&guest.member_id,&workspace,&server_id,&"4".repeat(64),&generation,&(NOW as i64)]).expect("guest member");
        client.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms) VALUES($1,$2,$3,$4,'Guest device','desktop','allowed',$5)",&[&workspace,&guest.member_id,&guest_device,&"5".repeat(64),&(NOW as i64)]).expect("guest device");
        client.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,$7,'active',$8,$8,$9,$9)",&[&guest.session_id,&workspace,&server_id,&guest.member_id,&"4".repeat(64),&guest_device,&generation,&(NOW as i64),&((NOW+86_400_000) as i64)]).expect("authenticated guest fixture");
        client.execute("UPDATE yichen_server.short_sessions SET idle_expires_at_unix_ms=$2,expires_at_unix_ms=$2 WHERE workspace_id=$1",&[&workspace,&((NOW+86_400_000) as i64)]).expect("bounded controlled sessions");
        sessions
            .record_successful_interaction(&guest.session_id, NOW)
            .expect("guest connected");
        let native_source = fixture.source.clone();
        let provider: Arc<
            dyn Fn(&str) -> Result<PixelRoomPublishedWorld, &'static str> + Send + Sync,
        > = Arc::new(move |owner| {
            if owner != native_source.owner_id {
                return Err("pixel_room.source_owner_mismatch");
            }
            publication::load_publication(&native_source).map(|snapshot| snapshot.world.clone())
        });
        let connect = || {
            let mut connection = catalog.connect(&target).expect("room connection");
            connection
                .batch_execute("SET lock_timeout='5s'; SET statement_timeout='8s';")
                .expect("bounded lock test");
            PostgresPixelRoomStore::new(connection)
                .with_owner_beichen_position_provider(provider.clone())
        };
        let store = connect();
        let source = fixture.snapshot();
        let read_actors = |source: &PixelRoomPublishedWorld, now: u64| {
            store
                .published_world_presences(
                    &ServerPixelRoomPresenceListRequest {
                        session: guest.clone(),
                        now_unix_ms: now,
                    },
                    source,
                )
                .expect("authenticated same-source actors")
                .actors
        };
        let guest_id = format!("beichen:{}", guest.member_id);
        assert!(
            update(
                &store,
                &source,
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Initial),
                    Some(initial.clone()),
                    101,
                    NOW + 10
                )
            )
            .expect("initial placement")
        );
        let first = read_actors(&fixture.snapshot(), NOW + 10)
            .into_iter()
            .find(|actor| actor.actor_id == guest_id)
            .expect("guest AI");
        assert_ne!(first.position, initial.position);
        let moved = free_position(&world, &[initial.position, first.position]);
        update(
            &store,
            &source,
            &update_request(
                &guest,
                Kind::Member,
                None,
                Some(moved.clone()),
                102,
                NOW + 20,
            ),
        )
        .expect("owner movement");
        update(
            &store,
            &source,
            &update_request(
                &guest,
                Kind::Beichen,
                Some(Intent::Status),
                Some(moved.clone()),
                103,
                NOW + 30,
            ),
        )
        .expect("status only");
        assert_eq!(
            read_actors(&fixture.snapshot(), NOW + 30)
                .iter()
                .find(|actor| actor.actor_id == guest_id)
                .expect("fixed companion")
                .position,
            first.position
        );
        let seat = seat_position(&world);
        client.execute("INSERT INTO yichen_server.pixel_room_world_presence(workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,furniture_instance_id,use_point_id,updated_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,'beichen',$3,$4,$5,$6,'sitting','',$7,$8,$9,$10)",
            &[&workspace,&owner.member_id,&"7".repeat(32),&seat.map_id,&(seat.position.column as i16),&(seat.position.row as i16),&seat.furniture_instance_id,&seat.use_point_id,&(NOW as i64),&((NOW+600_000) as i64)]).expect("old owner projection row is not an authenticated native reservation");
        update(
            &store,
            &source,
            &update_request(
                &guest,
                Kind::Beichen,
                Some(Intent::Command),
                Some(seat.clone()),
                104,
                NOW + 40,
            ),
        )
        .expect("guest sit");
        let mut work = moved.clone();
        work.action = Some(Action::Work);
        work.status_text = "Working".into();
        update(
            &store,
            &source,
            &update_request(
                &guest,
                Kind::Beichen,
                Some(Intent::Status),
                Some(work),
                105,
                NOW + 300,
            ),
        )
        .expect("seated status");
        let seated = read_actors(&fixture.snapshot(), NOW + 300)
            .into_iter()
            .find(|actor| actor.actor_id == guest_id)
            .expect("seated");
        assert_eq!(seated.position, seat.position);
        assert_eq!(seated.action, Some(Action::WorkSeated));
        let standing = free_position(&world, &[initial.position, moved.position]);
        assert!(
            update(
                &store,
                &source,
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(standing.clone()),
                    106,
                    NOW + 250
                )
            )
            .expect("status does not suppress human command")
        );
        assert!(
            !update(
                &store,
                &source,
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    107,
                    NOW + 249
                )
            )
            .expect("old command cannot roll back")
        );
        let owner_request = update_request(
            &owner,
            Kind::Beichen,
            Some(Intent::Command),
            Some(seat.clone()),
            108,
            NOW + 400,
        );
        store
            .with_owner_beichen_position_reservation(&owner_request, &fixture.snapshot(), || {
                write_native(&fixture.source, &seat, 108, NOW + 400)
            })
            .expect("native owner seat");
        assert_eq!(
            update(
                &store,
                &fixture.snapshot(),
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    109,
                    NOW + 401
                )
            )
            .expect_err("A actual SQLite anchor occupies seat")
            .kind(),
            ServerPixelRoomErrorKind::FurnitureOccupied
        );
        assert_eq!(
            update(
                &store,
                &source,
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    125,
                    NOW + 40_401,
                )
            )
            .expect_err("expired PG mirror cannot hide the fresh owner SQLite anchor")
            .kind(),
            ServerPixelRoomErrorKind::FurnitureOccupied
        );
        assert_eq!(
            read_actors(&fixture.snapshot(), NOW + 401)
                .iter()
                .find(|actor| actor.actor_id == guest_id)
                .expect("old guest anchor")
                .position,
            standing.position
        );
        let owner_stand = free_position(&world, &[standing.position, moved.position]);
        store
            .with_owner_beichen_position_reservation(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(owner_stand.clone()),
                    110,
                    NOW + 500,
                ),
                &fixture.snapshot(),
                || write_native(&fixture.source, &owner_stand, 110, NOW + 500),
            )
            .expect("release native seat");

        let before: String=client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",&[&workspace,&owner.member_id]).expect("before failure").get(0);
        assert!(matches!(
            store.with_owner_beichen_position_reservation(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    111,
                    NOW + 501
                ),
                &fixture.snapshot(),
                || Err::<(), _>("pixel_room.storage_unavailable")
            ),
            Err(PixelRoomBeichenReservationError::Write(
                "pixel_room.storage_unavailable"
            ))
        ));
        let after: String=client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",&[&workspace,&owner.member_id]).expect("after rollback").get(0);
        assert_eq!(
            before, after,
            "failed SQLite callback leaves no reservation"
        );

        let replay_request = command_request(&fixture.source, &seat, 108);
        let replay = |now| {
            position_replay(&fixture.source, &replay_request, now)
                .map(|data| data.map(|data| (data, Some(IdempotencyResultOrigin::Reused))))
        };
        let replay_pg = update_request(
            &owner,
            Kind::Beichen,
            Some(Intent::Command),
            Some(seat.clone()),
            108,
            NOW + 502,
        );
        let replayed = store
            .with_owner_beichen_position_reservation_idempotent(
                &replay_pg,
                &source,
                || replay(NOW + 502),
                || -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
                    panic!("completed replay cannot reserve or call native writer")
                },
            )
            .expect("completed owner replay");
        assert_eq!(replayed.1, Some(IdempotencyResultOrigin::Reused));
        let replayed_row: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'", &[&workspace,&owner.member_id]).expect("replay mirror").get(0);
        assert_eq!(
            replayed_row, before,
            "replay does not book the old seat again"
        );
        assert_eq!(
            fixture
                .snapshot()
                .owner_beichen_position()
                .expect("actual anchor")
                .position,
            owner_stand.position
        );

        let raced_request = command_request(&fixture.source, &owner_stand, 110);
        store
            .with_owner_beichen_position_reservation_idempotent(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(owner_stand.clone()),
                    110,
                    NOW + 503,
                ),
                &source,
                || Ok(None),
                || {
                    invoke_source_with_position_revision(
                        &fixture.source,
                        &raced_request,
                        Value::Null,
                        NOW + 503,
                        Some(0),
                    )
                },
            )
            .expect("concurrent completion discovered by the SQLite replay check");
        let raced_row: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'", &[&workspace,&owner.member_id]).expect("raced replay mirror").get(0);
        assert_eq!(
            raced_row, before,
            "late reused callback rolls back the temporary PG reservation"
        );

        let stale_request = command_request(&fixture.source, &seat, 126);
        assert!(matches!(
            store.with_owner_beichen_position_reservation(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    126,
                    NOW + 504
                ),
                &source,
                || {
                    let mut changed_world = world.clone();
                    changed_world["revision"] = json!(1);
                    open_store(&fixture.source.directory)?
                        .execute(
                            "INSERT INTO documents VALUES('published',1,?1)",
                            [changed_world.to_string()],
                        )
                        .map_err(db_error)?;
                    invoke_source_with_position_revision(
                        &fixture.source,
                        &stale_request,
                        Value::Null,
                        NOW + 504,
                        Some(0),
                    )
                    .map(|(data, _)| data)
                },
            ),
            Err(PixelRoomBeichenReservationError::Write(
                "pixel_room.revision_conflict"
            ))
        ));
        let revision_row: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'", &[&workspace,&owner.member_id]).expect("revision rollback mirror").get(0);
        assert_eq!(revision_row, before);
        assert!(
            position_replay(&fixture.source, &stale_request, NOW + 505)
                .expect("failed revision not replayed")
                .is_none()
        );
        assert!(matches!(store.with_owner_beichen_position_reservation(
            &update_request(&owner, Kind::Beichen, Some(Intent::Command), Some(owner_stand.clone()), 127, NOW + 505),
            &source, || -> Result<(), &'static str> { panic!("stale standing source cannot reach writer") },
        ), Err(PixelRoomBeichenReservationError::Room(error)) if error.kind() == ServerPixelRoomErrorKind::RevisionConflict));
        open_store(&fixture.source.directory)
            .expect("store")
            .execute("DELETE FROM documents WHERE channel='published'", [])
            .expect("restore canonical revision-zero fixture");

        let barrier = Arc::new(Barrier::new(2));
        let (sent, received) = mpsc::channel();
        let owner_store = connect();
        let guest_store = connect();
        let owner_source = fixture.snapshot();
        let guest_source = owner_source.clone();
        let owner_seat = seat.clone();
        let guest_seat = seat.clone();
        let actual_source = fixture.source.clone();
        let owner_scope = owner.clone();
        let guest_scope = guest.clone();
        let owner_barrier = barrier.clone();
        let owner_sent = sent.clone();
        let owner_thread = std::thread::spawn(move || {
            owner_barrier.wait();
            let result = owner_store.with_owner_beichen_position_reservation(
                &update_request(
                    &owner_scope,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(owner_seat.clone()),
                    112,
                    NOW + 1000,
                ),
                &owner_source,
                || write_native(&actual_source, &owner_seat, 112, NOW + 1000),
            );
            owner_sent.send(result.is_ok()).expect("owner result");
        });
        let guest_thread = std::thread::spawn(move || {
            barrier.wait();
            let result = update(
                &guest_store,
                &guest_source,
                &update_request(
                    &guest_scope,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(guest_seat),
                    113,
                    NOW + 1001,
                ),
            );
            sent.send(result.is_ok()).expect("guest result");
        });
        let successes = [
            received
                .recv_timeout(Duration::from_secs(12))
                .expect("bounded owner/guest result"),
            received
                .recv_timeout(Duration::from_secs(12))
                .expect("bounded second result"),
        ];
        owner_thread.join().expect("owner worker");
        guest_thread.join().expect("guest worker");
        assert_eq!(
            successes.into_iter().filter(|value| *value).count(),
            1,
            "furniture lock plus fresh native provider allows only one seat owner"
        );
        assert_eq!(fixture.snapshot().revision(), 0);

        update(
            &store,
            &fixture.snapshot(),
            &update_request(
                &guest,
                Kind::Beichen,
                Some(Intent::Command),
                Some(standing.clone()),
                114,
                NOW + 1100,
            ),
        )
        .expect("guest leaves contested seat");
        store
            .with_owner_beichen_position_reservation(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(owner_stand.clone()),
                    115,
                    NOW + 1101,
                ),
                &fixture.snapshot(),
                || write_native(&fixture.source, &owner_stand, 115, NOW + 1101),
            )
            .expect("owner leaves contested seat");
        update(
            &store,
            &fixture.snapshot(),
            &update_request(
                &guest,
                Kind::Beichen,
                Some(Intent::Command),
                Some(seat.clone()),
                116,
                NOW + 1200,
            ),
        )
        .expect("guest fixed seat");
        update(
            &store,
            &fixture.snapshot(),
            &update_request(&guest, Kind::Beichen, None, None, 117, NOW + 1201),
        )
        .expect("close visual lease");
        assert_eq!(
            read_actors(&fixture.snapshot(), NOW + 700_000)
                .iter()
                .find(|actor| actor.actor_id == guest_id)
                .expect("connected AI survives view close and seat TTL")
                .pose,
            Pose::Sitting
        );
        client.execute("UPDATE yichen_server.member_device_interactions SET last_successful_interaction_at_unix_ms=$3 WHERE workspace_id=$1 AND member_id=$2",&[&workspace,&guest.member_id,&((NOW-1_200_001) as i64)]).expect("actual guest disconnect");
        assert!(
            !read_actors(&fixture.snapshot(), NOW + 2000)
                .iter()
                .any(|actor| actor.actor_id == guest_id)
        );
        store
            .with_owner_beichen_position_reservation(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    118,
                    NOW + 2001,
                ),
                &fixture.snapshot(),
                || write_native(&fixture.source, &seat, 118, NOW + 2001),
            )
            .expect("disconnected seat can be claimed");
        sessions
            .record_successful_interaction(&guest.session_id, NOW + 2002)
            .expect("guest reconnect");
        let overlapping = read_actors(&fixture.snapshot(), NOW + 2002);
        for id in [guest_id.as_str(), "beichen"] {
            let actor = overlapping
                .iter()
                .find(|actor| actor.actor_id == id)
                .expect("reconnect preserves both companions");
            assert_eq!(actor.map_id, seat.map_id);
            assert_eq!(actor.position, seat.position);
            assert_eq!(actor.pose, Pose::Sitting);
            assert_eq!(actor.furniture_instance_id, seat.furniture_instance_id);
            assert_eq!(actor.use_point_id, seat.use_point_id);
        }
        assert!(
            overlapping
                .iter()
                .any(|actor| actor.actor_id == format!("member:{}", guest.member_id))
        );
        for (intent, key, now) in [
            (Intent::Status, 119, NOW + 2003),
            (Intent::Initial, 1191, NOW + 2004),
        ] {
            assert!(update(
                &store,
                &fixture.snapshot(),
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(intent),
                    Some(initial.clone()),
                    key,
                    now,
                )
            )
            .expect("non-command restore allows occupied fixed anchors"));
            let actors = read_actors(&fixture.snapshot(), now);
            for id in [guest_id.as_str(), "beichen"] {
                let actor = actors
                    .iter()
                    .find(|actor| actor.actor_id == id)
                    .expect("restored companion stays visible");
                assert_eq!(actor.position, seat.position);
                assert_eq!(actor.map_id, seat.map_id);
                assert_eq!(actor.pose, Pose::Sitting);
                assert_eq!(actor.furniture_instance_id, seat.furniture_instance_id);
                assert_eq!(actor.use_point_id, seat.use_point_id);
            }
        }
        let restored_anchor = client.query_one("SELECT beichen_position_initialized,beichen_position_updated_at_unix_ms FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",&[&workspace,&guest.member_id]).expect("restored original anchor metadata");
        assert!(restored_anchor.get::<_, bool>(0));
        assert_eq!(restored_anchor.get::<_, i64>(1), (NOW + 1200) as i64);
        assert_eq!(
            update(
                &store,
                &fixture.snapshot(),
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    1192,
                    NOW + 2005,
                )
            )
            .expect_err("special overlap does not authorize a new capacity reservation")
            .kind(),
            ServerPixelRoomErrorKind::FurnitureOccupied
        );
        assert!(matches!(
            store.with_owner_beichen_position_reservation(
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    1193,
                    NOW + 2006,
                ),
                &fixture.snapshot(),
                || -> Result<(), &'static str> {
                    panic!("overlap must not bypass the native command capacity guard")
                }
            ),
            Err(PixelRoomBeichenReservationError::Room(error))
                if error.kind() == ServerPixelRoomErrorKind::FurnitureOccupied
        ));
        assert_eq!(
            update(
                &store,
                &fixture.snapshot(),
                &update_request(
                    &guest,
                    Kind::Member,
                    None,
                    Some(seat.clone()),
                    1194,
                    NOW + 2007,
                )
            )
            .expect_err("ordinary member movement keeps furniture capacity protection")
            .kind(),
            ServerPixelRoomErrorKind::FurnitureOccupied
        );
        client.execute("UPDATE yichen_server.member_device_interactions SET last_successful_interaction_at_unix_ms=$3 WHERE workspace_id=$1 AND member_id=$2",&[&workspace,&guest.member_id,&((NOW+2010-1_200_001) as i64)]).expect("guest disconnect after overlapping recovery");
        let disconnected = read_actors(&fixture.snapshot(), NOW + 2010);
        assert!(!disconnected.iter().any(|actor| {
            actor.actor_id == guest_id
                || actor.actor_id == format!("member:{}", guest.member_id)
        }));
        assert!(disconnected.iter().any(|actor| actor.actor_id == "beichen"));
        sessions
            .record_successful_interaction(&guest.session_id, NOW + 2011)
            .expect("guest reconnect after actual disconnect");
        client.execute("UPDATE yichen_server.member_device_interactions SET last_successful_interaction_at_unix_ms=$3 WHERE workspace_id=$1 AND member_id=$2",&[&workspace,&owner.member_id,&((NOW+2011-1_200_001) as i64)]).expect("owner workspace disconnect");
        let owner_offline = read_actors(&fixture.snapshot(), NOW + 2011);
        assert!(!owner_offline.iter().any(|actor| {
            actor.actor_id == "beichen" || actor.actor_id == "owner"
        }));
        assert_eq!(
            owner_offline.iter().find(|actor| actor.actor_id == guest_id)
                .expect("connected guest keeps the old seat").position,
            seat.position
        );
        sessions
            .record_successful_interaction(&owner.session_id, NOW + 2012)
            .expect("owner workspace reconnect");
        let owner_reconnected = read_actors(&fixture.snapshot(), NOW + 2012);
        for id in [guest_id.as_str(), "beichen"] {
            assert_eq!(
                owner_reconnected.iter().find(|actor| actor.actor_id == id)
                    .expect("both old anchors return without relocation").position,
                seat.position
            );
        }
        update(
            &store,
            &fixture.snapshot(),
            &update_request(
                &guest,
                Kind::Beichen,
                Some(Intent::Command),
                Some(standing.clone()),
                120,
                NOW + 2013,
            ),
        )
        .expect("new human command moves only its own companion");
        let recovered = read_actors(&fixture.snapshot(), NOW + 2013);
        assert!(recovered.iter().any(|actor| actor.actor_id == guest_id));
        assert!(recovered.iter().any(|actor| actor.actor_id == "beichen"));

        let mut forged = update_request(
            &guest,
            Kind::Beichen,
            Some(Intent::Command),
            Some(seat.clone()),
            121,
            NOW + 2100,
        );
        forged.session.member_id = owner.member_id.clone();
        assert!(update(&store, &fixture.snapshot(), &forged).is_err());
        assert!(matches!(
            store.with_owner_beichen_position_reservation(
                &update_request(
                    &guest,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(seat.clone()),
                    122,
                    NOW + 2101
                ),
                &fixture.snapshot(),
                || -> Result<(), &'static str> {
                    panic!("foreign member must not reach native callback")
                }
            ),
            Err(PixelRoomBeichenReservationError::Room(_))
        ));
        assert_eq!(
            update(
                &store,
                &fixture.snapshot(),
                &update_request(
                    &owner,
                    Kind::Beichen,
                    Some(Intent::Command),
                    Some(owner_stand.clone()),
                    123,
                    NOW + 2102
                )
            )
            .expect_err("remote owner cannot impersonate native writer")
            .kind(),
            ServerPixelRoomErrorKind::StructureForbidden
        );

        // Reuse this cluster and its original presence advisory lock for a
        // Personal source SQLite writer versus an authenticated guest command.
        update(&store, &fixture.snapshot(), &update_request(&guest, Kind::Beichen,
            Some(Intent::Command), Some(standing.clone()), 130, NOW + 2150)).expect("guest clears source test seat");
        store.with_owner_beichen_position_reservation(&update_request(&owner, Kind::Beichen,
            Some(Intent::Command), Some(owner_stand.clone()), 131, NOW + 2151), &fixture.snapshot(),
            || write_native(&fixture.source, &owner_stand, 131, NOW + 2151)).expect("host clears source test seat");
        let host_ref = PdiHostSourceRefV1 { person_id: fixture.source.owner_id.clone(), device_id: device.clone(),
            source_workspace_id: fixture.source.workspace_id.clone() };
        let software = PdiSoftwareSourceRefV1 { person_id: fixture.source.owner_id.clone(), device_id: "e".repeat(32),
            source_workspace_id: "local".into(), software_id: "beichen".into() };
        let actor_key = "9".repeat(32);
        let source_actor = format!("beichen:pdi-{:x}", Sha256::digest(serde_json::to_vec(
            &("personal-pixel-source.v1", &host_ref, &software, &actor_key)).unwrap()));
        let source_ground = free_position(&world, &[owner_stand.position, standing.position, moved.position]);
        let sqlite = open_store(&fixture.source.directory).expect("original source store");
        sqlite.execute("INSERT INTO personal_beichen_placements(host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor,presence_json,revision,updated_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10)",
            params![host_ref.person_id, host_ref.device_id, host_ref.source_workspace_id, software.person_id,
                software.device_id, software.source_workspace_id, software.software_id, actor_key,
                serde_json::to_string(&source_ground).unwrap(), (NOW + 2152) as i64]).expect("one original source anchor");
        let singleton_before: (String, u64) = sqlite.query_row("SELECT presence_json,updated_ms FROM beichen_placement WHERE singleton=1", [],
            |row| Ok((row.get(0)?, row.get(1)?))).expect("host SQLite singleton before source writer");
        let mirror_before: String = client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",
            &[&workspace, &owner.member_id]).expect("host PG mirror before source writer").get(0);
        let row_before = personal_source_row(&fixture.source, &host_ref, &software, &actor_key).unwrap();
        let source_native = fixture.source.clone();
        let source_host = host_ref.clone();
        let source_software = software.clone();
        let source_key = actor_key.clone();
        let projected_actor = source_actor.clone();
        let source_provider: Arc<dyn Fn(&str) -> Result<PixelRoomPublishedWorld, &'static str> + Send + Sync> = Arc::new(move |owner| {
            if owner != source_native.owner_id { return Err("pixel_room.source_owner_mismatch"); }
            // Reread the original SQLite fact on every locked capacity check.
            let row = personal_source_row(&source_native, &source_host, &source_software, &source_key)?;
            let presence: ServerPixelRoomWorldPresenceDraft = serde_json::from_str(&row.0).map_err(|_| "pixel_room.storage_corrupt")?;
            publication::load_publication(&source_native)?.world.clone()
                .with_personal_beichen_positions(vec![(projected_actor.clone(), presence)])
                .map_err(|_| "pixel_room.storage_corrupt")
        });
        let refresh_provider = source_provider.clone();
        let refresh_owner = fixture.source.owner_id.clone();
        let source_snapshot = source_provider(&fixture.source.owner_id).expect("native source snapshot")
            .with_native_position_reader(Arc::new(move || refresh_provider(&refresh_owner)));
        let mut source_client = catalog.connect(&target).expect("independent source PG client");
        source_client.batch_execute("SET lock_timeout='5s'; SET statement_timeout='8s';").unwrap();
        let source_pid: i32 = source_client.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        let source_store = PostgresPixelRoomStore::new(source_client).with_owner_beichen_position_provider(source_provider.clone());
        let mut guest_client = catalog.connect(&target).expect("independent source-racing guest PG client");
        guest_client.batch_execute("SET lock_timeout='5s'; SET statement_timeout='8s';").unwrap();
        let guest_pid: i32 = guest_client.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        let guest_store = PostgresPixelRoomStore::new(guest_client).with_owner_beichen_position_provider(source_provider);
        let mut observer = catalog.connect(&target).expect("third PG lock observer");
        observer.batch_execute("SET statement_timeout='1s';").expect("bounded observer statements");
        let (entered_send, entered_receive) = mpsc::channel();
        let (release_send, release_receive) = mpsc::channel();
        let writer_source = fixture.source.clone();
        let writer_host = host_ref.clone();
        let writer_software = software.clone();
        let writer_key = actor_key.clone();
        let writer_scope = owner.clone();
        let writer_snapshot = source_snapshot.clone();
        let writer_seat = seat.clone();
        let source_thread = std::thread::spawn(move || {
            source_store.with_personal_beichen_position_reservation(&update_request(&writer_scope, Kind::Beichen,
                Some(Intent::Command), Some(writer_seat.clone()), 132, NOW + 2153), &writer_snapshot, &source_actor, || {
                entered_send.send(()).map_err(|_| "fixture.source_barrier_closed")?;
                release_receive.recv_timeout(Duration::from_secs(12)).map_err(|_| "fixture.source_release_timeout")?;
                let mut connection = open_store(&writer_source.directory)?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_error)?;
                let changed = tx.execute("UPDATE personal_beichen_placements SET presence_json=?9,revision=revision+1,updated_ms=?10 WHERE host_person=?1 AND host_device=?2 AND host_workspace=?3 AND source_person=?4 AND source_device=?5 AND source_workspace=?6 AND software=?7 AND actor=?8 AND revision=1",
                    params![writer_host.person_id, writer_host.device_id, writer_host.source_workspace_id,
                        writer_software.person_id, writer_software.device_id, writer_software.source_workspace_id,
                        writer_software.software_id, writer_key, serde_json::to_string(&writer_seat).map_err(|_| "pixel_room.invalid_payload")?,
                        (NOW + 2153) as i64]).map_err(db_error)?;
                if changed != 1 { return Err("pixel_room.revision_conflict"); }
                tx.commit().map_err(db_error)?;
                Ok(changed)
            })
        });
        let mut guest_thread = None;
        let mut probe_count = 0_u32;
        let observation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            entered_receive.recv_timeout(Duration::from_secs(8)).expect("source writer entered under real PG lock");
            let guest_scope = guest.clone();
            let guest_seat = seat.clone();
            guest_thread = Some(std::thread::spawn(move || update(&guest_store, &source_snapshot,
                &update_request(&guest_scope, Kind::Beichen, Some(Intent::Command), Some(guest_seat), 133, NOW + 2154))));
            // A third connection proves the actual blocker, not elapsed sleep.
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut observed = false;
            while std::time::Instant::now() < deadline {
                probe_count += 1;
                let row = observer.query_one("SELECT EXISTS(SELECT 1 FROM pg_stat_activity a JOIN pg_locks l ON l.pid=a.pid WHERE a.pid=$1 AND a.wait_event_type='Lock' AND a.wait_event='advisory' AND l.locktype='advisory' AND NOT l.granted AND l.classid::bigint=((hashtextextended($3,90421122)>>32)&4294967295) AND l.objid::bigint=(hashtextextended($3,90421122)&4294967295) AND l.objsubid=1 AND $2=ANY(pg_blocking_pids(a.pid)))",
                    &[&guest_pid, &source_pid, &format!("{workspace}:presence")]).expect("bounded original presence-lock blocker diagnostic");
                if row.get::<_, bool>(0) { observed = true; break; }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(observed, "guest backend {guest_pid} must wait on the original advisory lock held by source backend {source_pid}");
        }));
        // Release and join both workers even when the diagnostic assertion fails.
        let released = release_send.send(());
        let source_result = source_thread.join();
        let guest_result = guest_thread.map(|thread| thread.join());
        eprintln!("personal-source-seat-lock-observer source_pid={source_pid} guest_pid={guest_pid} probe_count={probe_count} interval_ms=10");
        if let Err(panic) = observation { std::panic::resume_unwind(panic); }
        released.expect("release source writer");
        assert_eq!(source_result.expect("source worker").expect("source reservation commits"), 1);
        assert_eq!(guest_result.expect("guest worker was started").expect("guest worker")
            .expect_err("guest rereads original source SQLite anchor after lock release").kind(), ServerPixelRoomErrorKind::FurnitureOccupied);
        let row_after = personal_source_row(&fixture.source, &host_ref, &software, &actor_key).unwrap();
        assert_eq!(serde_json::from_str::<ServerPixelRoomWorldPresenceDraft>(&row_after.0).unwrap(), seat);
        assert_eq!((row_before.1, row_after.1, row_after.2), (1, 2, NOW + 2153), "exactly one source CAS");
        assert_eq!(sqlite.query_row::<u64, _, _>("SELECT count(*) FROM personal_beichen_placements", [], |row| row.get(0)).unwrap(), 1);
        assert_eq!(sqlite.query_row::<(String, u64), _, _>("SELECT presence_json,updated_ms FROM beichen_placement WHERE singleton=1", [],
            |row| Ok((row.get(0)?, row.get(1)?))).unwrap(), singleton_before, "source write never changes host singleton");
        assert_eq!(client.query_one("SELECT row_to_json(p)::text FROM yichen_server.pixel_room_world_presence p WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",
            &[&workspace, &owner.member_id]).unwrap().get::<_, String>(0), mirror_before, "source reservation never changes host PG mirror");
        eprintln!("personal-source-seat-lock source_pid={source_pid} guest_pid={guest_pid} advisory_blocker_observed=true source_cas=1 guest=FurnitureOccupied host_sqlite_unchanged=true host_pg_unchanged=true");

        client.batch_execute("CREATE FUNCTION yichen_server.reject_position_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture commit failure'; END; $$; CREATE CONSTRAINT TRIGGER reject_position_commit AFTER INSERT OR UPDATE ON yichen_server.pixel_room_world_presence DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION yichen_server.reject_position_commit();").expect("isolated commit failure");
        let last = update_request(
            &owner,
            Kind::Beichen,
            Some(Intent::Command),
            Some(owner_stand.clone()),
            124,
            NOW + 2200,
        );
        assert!(matches!(
            store.with_owner_beichen_position_reservation(&last, &fixture.snapshot(), || {
                write_native(&fixture.source, &owner_stand, 124, NOW + 2200)
            }),
            Err(PixelRoomBeichenReservationError::CommitOutcomeUnknown)
        ));
        assert_eq!(
            fixture
                .snapshot()
                .owner_beichen_position()
                .expect("native command readback despite PG unknown")
                .position,
            owner_stand.position
        );
        let reservation=client.query_one("SELECT expires_at_unix_ms-updated_at_unix_ms,beichen_position_initialized FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=$2 AND actor_kind='beichen'",&[&workspace,&owner.member_id]).expect("bounded existing reservation");
        assert!(reservation.get::<_, i64>(0) <= 30_000);
        assert!(!reservation.get::<_, bool>(1));
    }));
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated PG");
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}
