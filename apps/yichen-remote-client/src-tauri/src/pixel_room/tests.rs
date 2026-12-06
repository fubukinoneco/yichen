use serde_json::json;
use yichen_contracts::*;
use yichen_interconnect::client::capability_request;

use super::*;

fn session() -> RemoteAuthenticatedSession {
    RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION, session_id: "2".repeat(32),
        kind: RemoteAuthenticatedSessionKind::ServerMember, server_id: Some("3".repeat(32)), workspace_id: "1".repeat(32),
        person_id: "4".repeat(64), device_id: "5".repeat(32), member_id: Some("6".repeat(32)),
        granted_capabilities: vec!["pixel_room.presence".into(), "pixel_room.read".into()], policy_generation: 1,
        created_at_unix_ms: 1, idle_expires_at_unix_ms: 60_000, expires_at_unix_ms: 60_000 }
}

fn part() -> ServerPixelRoomMapWritePart {
    ServerPixelRoomMapWritePart { mutation_id: "7".repeat(32), upload_id: "8".repeat(32), map_id: "member-room".into(),
        expected_revision: 4, part_index: 0, part_count: 1, total_byte_length: 2, fragment: "{}".into(), expected_binding: None }
}

#[test]
fn fixed_pixel_mutations_keep_effect_and_intent_without_actor_or_legacy_routes() {
    session().validate().unwrap();
    let mutation = PixelRoomMutation::MapPart { part: part() };
    let invocation = mutation.invocation(&session(), 1).unwrap();
    assert_eq!(invocation.effect, RemoteRequestEffect::Mutation);
    assert_eq!(invocation.action, "pixel_room.map_write_part");
    assert_eq!(invocation.arguments["mutation_id"], invocation.idempotency_key.as_ref().unwrap().as_str());
    let request = capability_request(&invocation, &session(), "pixel_room.read", 1).unwrap();
    let mut reauthenticated = session(); reauthenticated.session_id = "9".repeat(32);
    let retry = capability_request(&mutation.invocation(&reauthenticated, 2).unwrap(), &reauthenticated, "pixel_room.read", 2).unwrap();
    assert_eq!(request.idempotency, retry.idempotency);
    let mut changed = part(); changed.fragment = "[]".into();
    let changed = capability_request(&PixelRoomMutation::MapPart { part: changed }.invocation(&session(), 2).unwrap(),
        &session(), "pixel_room.read", 2).unwrap();
    assert_ne!(request.idempotency.unwrap().request_fingerprint, changed.idempotency.unwrap().request_fingerprint);
    for value in [json!({"kind":"world_write_part", "world":{}}), json!({"kind":"asset_upload", "path":"canary"}),
        json!({"kind":"map_part", "part":part(), "native_core":true}),
        json!({"kind":"presence", "mutation_id":"7".repeat(32), "view_id":"8".repeat(32), "presence":null, "actor_kind":"beichen"}),
        json!({"kind":"presences", "member_id":"a".repeat(32)})] {
        assert!(serde_json::from_value::<PixelRoomMutation>(value.clone()).is_err()
            && serde_json::from_value::<PixelRoomRead>(value).is_err());
    }
    let read = PixelRoomRead::World { byte_offset: 0, max_bytes: 24 * 1024, expected_revision: None, expected_source_revision: None };
    assert_eq!(read.invocation(&session(), 1).unwrap().arguments["channel"], "published");
}

#[test]
fn pixel_reads_require_exact_member_publication_and_contiguous_fragment() {
    let read = PixelRoomRead::World { byte_offset: 0, max_bytes: 24 * 1024, expected_revision: Some(4), expected_source_revision: Some(4) };
    let data = json!({"range":{"revision":4,"source_revision":4,"source_channel":"published","fragment":"{}",
        "next_byte_offset":null,"total_byte_length":2,"current_member_id":"6".repeat(32),"current_member_display_name":"Synthetic",
        "role_kind":"core_administrator","published_source":{"owner_person_id":"b".repeat(64),"personal_workspace_id":"c".repeat(32),
            "owner_member_id":"d".repeat(32),"framework_actor_id":"e".repeat(32)}}});
    assert!(read.validate_result(&data, &session()).is_ok());
    for (field, value) in [("current_member_id", json!("a".repeat(32))), ("source_channel", json!("draft")),
        ("source_revision", json!(3)), ("next_byte_offset", json!(1)), ("total_byte_length", json!(4)),
        ("published_source", json!(null))] {
        let mut wrong = data.clone(); wrong["range"][field] = value;
        assert!(read.validate_result(&wrong, &session()).is_err());
    }
    let presence = PixelRoomRead::Presences {};
    let mut data = json!({"snapshot":{"actors":[],"current_member_id":"6".repeat(32),"world_revision":4,
        "server_now_unix_ms":1,"server_utc_offset_minutes":0,"server_beichen_activity":null,
        "server_beichen_status_text":null,"server_beichen_updated_at_unix_ms":null}});
    assert!(presence.validate_result(&data, &session()).is_ok());
    data["snapshot"]["current_member_id"] = json!("a".repeat(32));
    assert!(presence.validate_result(&data, &session()).is_err());
}

#[test]
fn world_read_wire_budget_preserves_original_validation_and_complete_utf8_pages() {
    let authenticated = session();
    let content = "界".repeat(26_000);
    let mut assembled = String::new();
    let mut pages = 0;
    while assembled.len() < content.len() {
        let original = PixelRoomRead::World { byte_offset: assembled.len() as u32,
            max_bytes: SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES as u32,
            expected_revision: Some(4), expected_source_revision: Some(4) };
        original.validate_arguments(&authenticated, 1).unwrap();
        let wire = original.wire_bounded();
        let invocation = wire.invocation(&authenticated, 1).unwrap();
        assert_eq!(invocation.arguments["byte_offset"], assembled.len());
        assert_eq!(invocation.arguments["max_bytes"], super::request::WORLD_READ_WIRE_SAFE_BYTES);
        assert_eq!(invocation.arguments["expected_revision"], 4);
        assert_eq!(invocation.arguments["expected_source_revision"], 4);
        let offset = assembled.len();
        let mut end = (offset + invocation.arguments["max_bytes"].as_u64().unwrap() as usize).min(content.len());
        while !content.is_char_boundary(end) { end -= 1; }
        let data = json!({"range":{"revision":4,"source_revision":4,"source_channel":"published",
            "fragment":&content[offset..end],"next_byte_offset":(end < content.len()).then_some(end),
            "total_byte_length":content.len(),"current_member_id":"6".repeat(32),"current_member_display_name":"Synthetic",
            "role_kind":"member","published_source":{"owner_person_id":"b".repeat(64),"personal_workspace_id":"c".repeat(32),
                "owner_member_id":"d".repeat(32),"framework_actor_id":null}}});
        let checked = wire.validate_result(&data, &authenticated).unwrap();
        assembled.push_str(checked["range"]["fragment"].as_str().unwrap());
        assert_eq!(assembled.len(), end);
        if pages == 0 {
            let mut oversized = data.clone();
            oversized["range"]["fragment"] = json!("a".repeat(SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES));
            oversized["range"]["next_byte_offset"] = json!(SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES);
            assert!(wire.validate_result(&oversized, &authenticated).is_err());
        }
        pages += 1;
    }
    assert!(pages > 1);
    assert_eq!(assembled.as_bytes(), content.as_bytes());
    for max_bytes in [0, SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES as u32 + 1, u32::MAX] {
        let original = PixelRoomRead::World { byte_offset: 0, max_bytes, expected_revision: None, expected_source_revision: None };
        assert!(original.validate_arguments(&authenticated, 1).is_err(), "invalid input is rejected before any narrowing");
    }
    let outside = PixelRoomRead::World { byte_offset: SERVER_PIXEL_ROOM_WORLD_MAX_BYTES as u32 + 1,
        max_bytes: 32 * 1024, expected_revision: None, expected_source_revision: None };
    assert!(outside.validate_arguments(&authenticated, 1).is_err());
}

#[test]
fn pixel_receipts_bind_original_upload_part_count_and_revision() {
    let mutation = PixelRoomMutation::MapPart { part: part() };
    let data = json!({"progress":{"upload_id":"8".repeat(32),"received_parts":1,"committed":true,"changed":true,"revision":5}});
    assert!(mutation.validate_result(&data, &session()).is_ok());
    for (field, value) in [("upload_id", json!("a".repeat(32))), ("received_parts", json!(0)),
        ("committed", json!(false)), ("revision", json!(6))] {
        let mut wrong = data.clone(); wrong["progress"][field] = value;
        assert!(mutation.validate_result(&wrong, &session()).is_err());
    }
    let abort = PixelRoomMutation::Abort { abort: ServerPixelRoomMapUploadAbort { mutation_id:"7".repeat(32),upload_id:"8".repeat(32) } };
    assert!(abort.validate_result(&json!({"aborted":true}), &session()).is_ok());
    assert!(abort.validate_result(&json!({"aborted":false}), &session()).is_err());
}
