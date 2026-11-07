use super::*;
use yichen_contracts::{RemoteRequestEffect, WorkspaceRemoteCapabilityInvokeRequest};

fn invoke(host: &NativeApp, action: &str, effect: RemoteRequestEffect, arguments: Value) -> Value {
    let key = (effect == RemoteRequestEffect::Mutation).then(|| ipc::random_hex(16).unwrap());
    let mut arguments = arguments;
    if let Some(key) = &key { arguments["mutation_id"] = json!(key); }
    let request = WorkspaceRemoteCapabilityInvokeRequest {
        workspace_id: host.scope.profile.personal_workspace_id().into(), content_id: "system.pixel_room".into(),
        action: action.into(), effect, idempotency_key: key, arguments,
    };
    request.validate().unwrap();
    let identity = host.app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(&host.scope).unwrap();
    let (result, _) = crate::personal_pixel_room::invoke_for_profile_with_room_command_guard(
        host.app.handle(), &host.scope, &host.scope.profile, &request,
        &host.app.state::<DesktopBeichenState>(), ipc::unix_time_ms().unwrap(),
    ).unwrap();
    identity.check_interconnect_scope(&host.scope).unwrap();
    result.data
}

pub(super) fn read(host: &NativeApp, channel: &str) -> Value {
    let mut encoded = String::new();
    let mut revision = None;
    let mut source_revision = None;
    for _ in 0..128 {
        let value = invoke(host, "pixel_room.world_read", RemoteRequestEffect::ReadOnly,
            json!({"channel":channel,"byte_offset":encoded.len(),"max_bytes":24*1024,
                "expected_revision":revision,"expected_source_revision":source_revision}));
        let range = &value["range"];
        revision = Some(range["revision"].as_u64().unwrap());
        source_revision = Some(range["source_revision"].as_u64().unwrap());
        encoded.push_str(range["fragment"].as_str().unwrap());
        assert!(encoded.len() <= yichen_contracts::SERVER_PIXEL_ROOM_WORLD_MAX_BYTES);
        if range["next_byte_offset"].is_null() {
            return serde_json::from_str(&encoded).unwrap();
        }
        assert_eq!(range["next_byte_offset"].as_u64().unwrap() as usize, encoded.len());
    }
    panic!("bounded original native publication read did not finish");
}

pub(super) fn fragments(encoded: &str) -> Vec<String> {
    let mut parts = vec![];
    let mut offset = 0;
    while offset < encoded.len() {
        let mut end = (offset + 24 * 1024).min(encoded.len());
        while !encoded.is_char_boundary(end) { end -= 1; }
        assert!(end > offset);
        parts.push(encoded[offset..end].into());
        offset = end;
    }
    assert!(parts.len() <= usize::from(yichen_contracts::SERVER_PIXEL_ROOM_WORLD_MAX_PARTS));
    parts
}

pub(super) fn save(host: &NativeApp, world: &Value, mode: &str, expected_revision: u64,
    expected_source_revision: Option<u64>) -> u64 {
    yichen_server::validate_pixel_room_world_document(world, mode == "publish").unwrap();
    let encoded = serde_json::to_string(world).unwrap();
    assert!(encoded.len() <= yichen_contracts::SERVER_PIXEL_ROOM_WORLD_MAX_BYTES);
    let parts = fragments(&encoded);
    let upload = ipc::random_hex(16).unwrap();
    let mut result = Value::Null;
    for (index, fragment) in parts.iter().enumerate() {
        result = invoke(host, "pixel_room.world_write_part", RemoteRequestEffect::Mutation,
            json!({"upload_id":upload,"mode":mode,"expected_revision":expected_revision,
                "expected_source_revision":expected_source_revision,"part_index":index,
                "part_count":parts.len(),"total_byte_length":encoded.len(),"fragment":fragment}));
        assert_eq!(result["progress"]["received_parts"], index + 1);
        assert_eq!(result["progress"]["committed"], index + 1 == parts.len());
    }
    result["progress"]["revision"].as_u64().unwrap()
}

pub(super) fn full_owner_layout(original: &Value) -> Value {
    let mut full = original.clone();
    while full["maps"].as_array().unwrap().len() < 32 {
        let count = full["maps"].as_array().unwrap().len();
        let mut map = full["maps"][0].clone();
        map["id"] = json!(format!("synthetic-owner-capacity-{count}"));
        map["furniture"] = json!([]);
        map["portals"] = json!([]);
        full["maps"].as_array_mut().unwrap().push(map);
    }
    yichen_server::validate_pixel_room_world_document(&full, true).unwrap();
    assert!(serde_json::to_vec(&full).unwrap().len() <= yichen_contracts::SERVER_PIXEL_ROOM_WORLD_MAX_BYTES);
    full
}

pub(super) fn assert_retired_scope_cannot_initialize(host: &NativeApp,
    binding: &yichen_server::ServerPixelRoomPublicationBinding) {
    let captured = crate::personal_pixel_room::shared_room_provider(host.app.handle().clone(), host.scope.clone());
    let database = host.scope.profile.paths().personal_workspace_directory().join("pixel-room/room.sqlite3");
    let connection = rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    connection.busy_timeout(Duration::from_millis(500)).unwrap();
    let documents = || {
        let mut statement = connection.prepare("SELECT channel,revision,world_json FROM documents ORDER BY channel").unwrap();
        let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?, row.get::<_, String>(2)?))).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    };
    let before = documents();
    require_success(&host.app.state::<DesktopIdentityState>().handle_logout(test_command(
        crate::auth::IDENTITY_LOGOUT_COMMAND, "pixel-source-scope-change", yichen_contracts::IdentityLogoutRequest {},
    )).unwrap().outcome, "normal pixel source owner logout");
    assert_eq!(captured(binding, crate::personal_pixel_room::SharedRoomCall::Initialize).err(),
        Some("remote.request_context_changed"), "the captured listener must reject its retired native scope before opening the writer");
    assert_eq!(documents(), before, "retiring the original scope must not change either published or retained draft bytes");
}
