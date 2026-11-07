use super::*;
use yichen_contracts::{RemoteRequestEffect, RemoteWireRequest, ServerMemberStatus,
    ServerPixelRoomMapWritePart, ServerPixelRoomSessionRequest, ServerPixelRoomWorldChannel,
    ServerPixelRoomWorldReadRequest, WorkspaceRemoteCapabilityInvokeRequest};
use yichen_remote_client::{PixelRoomMutation, PixelRoomRead};

mod native_owner { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/pixel/native_owner.rs")); }
mod native_authorization { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/pixel/native_authorization.rs")); }
mod ts_bridge { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/pixel/ts_bridge.rs")); }

fn read(client: &client::OwnedClient, target: &str) -> Value {
    let selected = client.selected(target);
    let mut encoded = String::new();
    let mut revision = None;
    let mut source_revision = None;
    for _ in 0..128 {
        let value = client_success(client.client.pixel_room_read(&selected, PixelRoomRead::World {
            byte_offset: encoded.len() as u32, max_bytes: 24 * 1024, expected_revision: revision,
            expected_source_revision: source_revision }), "actual_published_pixel_read");
        let range = &value.data["range"];
        revision = Some(range["revision"].as_u64().unwrap());
        source_revision = Some(range["source_revision"].as_u64().unwrap());
        encoded.push_str(range["fragment"].as_str().unwrap());
        assert!(encoded.len() <= yichen_contracts::SERVER_PIXEL_ROOM_WORLD_MAX_BYTES);
        if range["next_byte_offset"].is_null() { return serde_json::from_str(&encoded).unwrap(); }
        assert_eq!(range["next_byte_offset"].as_u64().unwrap() as usize, encoded.len());
    }
    panic!("bounded published world must progress and finish");
}

fn part(world: &Value, map_id: &str, name: &str) -> ServerPixelRoomMapWritePart {
    let mut map = world["maps"].as_array().unwrap().iter().find(|map| map["id"] == map_id).unwrap().clone();
    map["name"] = json!(name);
    let fragment = serde_json::to_string(&json!({"map":map,"added_tile_definitions":[],"added_furniture_definitions":[]})).unwrap();
    let part = ServerPixelRoomMapWritePart { mutation_id: ipc::random_hex(16).unwrap(), upload_id: ipc::random_hex(16).unwrap(),
        map_id: map_id.into(), expected_revision: world["revision"].as_u64().unwrap(), part_index: 0, part_count: 1,
        total_byte_length: fragment.len(), fragment, expected_binding: None };
    part.validate().unwrap(); part
}

fn write(client: &client::OwnedClient, target: &str, part: ServerPixelRoomMapWritePart) -> Value {
    serde_json::to_value(client_success(client.client.pixel_room_mutate(&client.selected(target),
        PixelRoomMutation::MapPart { part }), "actual_fixed_map_write")).unwrap()
}

fn legacy_denied(issuer: &NativeApp, known: &KnownWorkspaceConnection) {
    let WorkspaceInvitation::Server { server_license } = yichen_interconnect::decode_invitation_code(&known.invitation_code).unwrap()
        else { panic!("only the owned pinned Server source"); };
    let session = issuer.app.state::<DesktopInterconnectState>().cached_remote_session(&known.workspace_id,
        &issuer.scope.native.owner_person_id, &issuer.scope.native.device_id,
        &server_license.claims.tls_certificate_sha256, ipc::unix_time_ms().unwrap()).unwrap().unwrap();
    let pin = yichen_interconnect::verify_known_server_license(&server_license).unwrap();
    let mut connection = yichen_interconnect::RemoteTlsClient::new(&pin, yichen_interconnect::RemoteTransportTimeouts::default())
        .unwrap().connect_candidates(&server_license.claims.candidate_addresses).unwrap();
    for action in ["pixel_room.world_write_part", "pixel_room.document_update", "pixel_room.image_upload_begin"] {
        let key = ipc::random_hex(16).unwrap();
        let invocation = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: known.workspace_id.clone(),
            content_id: "server.pixel_room".into(), action: action.into(), effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some(key.clone()), arguments: json!({"mutation_id":key}) };
        invocation.validate().unwrap();
        let request = yichen_interconnect::client::capability_request(&invocation, &session,
            "pixel_room.read", ipc::unix_time_ms().unwrap()).unwrap();
        request.validate_wire_size().unwrap();
        let response = yichen_interconnect::client::exchange_raw(&mut connection,
            &RemoteWireRequest::Session { request: Box::new(request.clone()) }, &ipc::random_hex(16).unwrap()).unwrap();
        let Err(yichen_interconnect::client::ClientError::Remote(error)) =
            yichen_interconnect::client::session_response(&request, response) else { panic!("the actual Host must return a validated rejection"); };
        assert!(matches!(error.code.as_str(), "remote.pixel_room_world_read_only" | "remote.capability_forbidden"
            | "remote.capability_operation_unsupported"), "the actual legacy route is rejected, not an invalid key or session");
    }
    connection.shutdown().unwrap();
}

#[test]
fn static_pixel_editor_arguments_use_original_budgets_before_native_bootstrap() {
    RegistrationInputs::new().password_authentication().validate().unwrap();
    RegistrationInputs::with_account("synthetic_pixel_other_member").password_authentication().validate().unwrap();
    let session = ServerPixelRoomSessionRequest { workspace_id: "1".repeat(32), session_id: "2".repeat(32),
        member_id: "3".repeat(32), session_policy_generation: 1 };
    ServerPixelRoomWorldReadRequest { session, channel: ServerPixelRoomWorldChannel::Published, byte_offset: 0,
        max_bytes: 24 * 1024, expected_revision: None, expected_source_revision: None, now_unix_ms: 1_800_000_000_000 }.validate().unwrap();
    let world: Value = serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../yichen-desktop-ui/src/modules/pixel-room/world-template.json"))).unwrap();
    let full = native_owner::full_owner_layout(&world);
    assert_eq!(full["maps"].as_array().unwrap().len(), 32);
    let encoded = serde_json::to_string(&full).unwrap();
    let pieces = native_owner::fragments(&encoded);
    assert_eq!(pieces.concat(), encoded);
    for (index, fragment) in pieces.iter().enumerate() {
        let part = ServerPixelRoomMapWritePart { mutation_id: "4".repeat(32), upload_id: "5".repeat(32),
            map_id: "synthetic-map".into(), expected_revision: 0, part_index: index as u16,
            part_count: pieces.len() as u16, total_byte_length: encoded.len(), fragment: fragment.clone(), expected_binding: None };
        part.validate().unwrap();
    }
    serde_json::from_value::<PixelRoomRead>(json!({"kind":"world","byte_offset":0,"max_bytes":24*1024,
        "expected_revision":null,"expected_source_revision":null})).unwrap();
}

#[test]
#[ignore = "owned synthetic Wry Host/PG and fixed TS stdio editor; injected secrets, no client windows/provider/system credentials"]
fn real_thin_pixel_editor_uses_native_map_owner_and_recovers_blocked_page_in_same_session() {
    static_pixel_editor_arguments_use_original_budgets_before_native_bootstrap();
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let approved = workspace.join(".validation/remote-client-pixel-20261008");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("host-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
    let mut stages = Stages::new(&root);
    stages.mark("pixel_bootstrap_started");
    let mut host = NativeApp::new(&root.join("host"), &runtime, "pixel-host", "e");
    let mut issuer = NativeApp::new(&root.join("issuer"), &runtime, "pixel-issuer", "f");
    let mut other_issuer = NativeApp::new(&root.join("other-issuer"), &runtime, "pixel-other", "8");
    let (initialized, context) = start_host(&host, &root);
    let published_forum = forum::publish(&host, &initialized);
    let original = native_owner::read(&host, "published");
    let full = native_owner::full_owner_layout(&original);
    assert_eq!(native_owner::save(&host, &full, "publish", 0, None), 1);
    context.page_store.set_content_enabled(&initialized.workspace.workspace_id, "server.pixel_room", true, ipc::unix_time_ms().unwrap()).unwrap();
    native_authorization::activate_after_legacy_publication(&host, &initialized.workspace.workspace_id);
    let first_inputs = RegistrationInputs::new();
    let other_inputs = RegistrationInputs::with_account("synthetic_pixel_other_member");
    let (known, _, _) = super::super::bootstrap::join_with_page(&host, &issuer, &initialized, &context, &first_inputs);
    let (other_known, _, _) = super::super::bootstrap::join_with_page(&host, &other_issuer, &initialized, &context, &other_inputs);
    let member = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let other_member = other_known.member_card.as_ref().unwrap().claims.member_id.clone();
    assert_ne!(member, other_member);
    let target = initialized.workspace.workspace_id.clone();
    let invitation = yichen_interconnect::encode_invitation_code(&WorkspaceInvitation::Server { server_license: initialized.license.clone() }).unwrap();
    let identity = issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&issuer.scope,
        |identity, _, _| Ok(identity.identity().clone())).unwrap();
    let other_identity = other_issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&other_issuer.scope,
        |identity, _, _| Ok(identity.identity().clone())).unwrap();
    let mut first = client::OwnedClient::import(&root.join("first"), &issuer.scope.profile.paths().identity_directory().join("formal.yid"),
        "pixel-issuer", "pixel-issuer isolated formal identity passphrase", &identity);
    let mut second = client::OwnedClient::import(&root.join("second"), &issuer.scope.profile.paths().identity_directory().join("formal.yid"),
        "pixel-issuer", "pixel-issuer isolated formal identity passphrase", &identity);
    let mut other = client::OwnedClient::import(&root.join("other"), &other_issuer.scope.profile.paths().identity_directory().join("formal.yid"),
        "pixel-other", "pixel-other isolated formal identity passphrase", &other_identity);
    assert_eq!(first.login(&invitation, first_inputs.password_authentication()), target);
    assert_eq!(second.login(&invitation, first_inputs.password_authentication()), target);
    assert_eq!(other.login(&invitation, other_inputs.password_authentication()), target);
    assert_eq!(first.person, second.person); assert_ne!(first.device, second.device);
    for client in [&first, &second, &other] {
        let source = &client.client.snapshot().unwrap().sources[0];
        assert!(source.status == yichen_remote_client::ConnectionStatus::Connected);
        assert!(!source.pixel_room_available && source.forum_available);
        forum::assert_reads(client, &target, &published_forum);
    }
    assert_eq!(native_owner::read(&host, "published")["maps"].as_array().unwrap().len(), 32);
    let mut observer = host.app.state::<DesktopPostgresState>().connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap();
    let first_session = actual_session(&mut observer, &target, &member, &first);
    actual_session(&mut observer, &target, &member, &second);
    actual_session(&mut observer, &target, &other_member, &other);
    stages.mark("real_capacity_blocks_pixel_only_login_and_forum_remain_usable");

    assert_eq!(native_owner::save(&host, &original, "publish", 1, None), 2);
    let mut draft = original.clone(); draft["maps"][0]["name"] = json!("Native retained old design");
    native_owner::save(&host, &draft, "draft", 0, Some(2));
    let editor = ts_bridge::run(&workspace, &first, &target, &member, &mut stages);
    assert!(first.client.snapshot().unwrap().sources[0].pixel_room_available);
    assert_eq!(actual_session(&mut observer, &target, &member, &first), first_session,
        "explicit signed page refresh and Initialize recover within the original session, not a relogin");
    let after_editor = native_owner::read(&host, "published");
    assert_eq!(after_editor["revision"], editor.evidence.final_revision);
    assert_eq!(after_editor["maps"].as_array().unwrap().iter().find(|map| map["id"] == editor.evidence.private_map_id).unwrap()["name"], "Actual thin private design");
    assert_eq!(after_editor["maps"].as_array().unwrap().iter().find(|map| map["id"] == editor.evidence.public_map_id).unwrap()["name"], "Actual thin public design");
    assert_eq!(read(&first, &target), after_editor);
    forum::assert_reads(&first, &target, &published_forum);
    stages.mark("same_session_page_recovery_actual_ts_map_receipts_and_sqlite_readback");

    client_success(second.client.refresh_workspace_page(&second.selected(&target)), "second_device_page_refresh");
    let same = read(&second, &target);
    assert_eq!(same, after_editor);
    let owner_key = format!("member:{target}:{member}");
    assert_eq!(same["maps"].as_array().unwrap().iter().filter(|map| map["ownership"]["ownerId"] == owner_key).count(), 1);
    for (part, receipt) in &editor.mutations { assert_eq!(write(&first, &target, part.clone()), *receipt); }
    assert_eq!(native_owner::read(&host, "published"), after_editor);
    let mut conflict = editor.mutations[0].0.clone(); conflict.fragment.push(' '); conflict.total_byte_length += 1;
    assert_eq!(first.client.pixel_room_mutate(&first.selected(&target), PixelRoomMutation::MapPart { part: conflict }).err().unwrap().code(),
        "remote.idempotency_conflict");
    assert_eq!(native_owner::read(&host, "published"), after_editor);

    client_success(other.client.refresh_workspace_page(&other.selected(&target)), "other_member_page_refresh");
    let other_world = read(&other, &target);
    let forbidden = part(&other_world, &editor.evidence.private_map_id, "Another member must not write");
    assert!(other.client.pixel_room_mutate(&other.selected(&target), PixelRoomMutation::MapPart { part: forbidden }).is_err());
    assert_eq!(native_owner::read(&host, "published"), other_world);
    let public_write = part(&other_world, &editor.evidence.public_map_id, "Public design by the other member");
    write(&other, &target, public_write);
    let before_legacy = native_owner::read(&host, "published");
    legacy_denied(&issuer, &known);
    assert_eq!(native_owner::read(&host, "published"), before_legacy);
    stages.mark("same_member_room_exact_replay_conflict_other_private_and_legacy_routes");

    let revision = before_legacy["revision"].as_u64().unwrap();
    native_owner::save(&host, &draft, "publish", revision, None);
    let merged = native_owner::read(&host, "published");
    assert_eq!(merged["maps"][0]["name"], "Native retained old design");
    for map in before_legacy["maps"].as_array().unwrap().iter().filter(|map| map["ownership"]["ownerId"] != host.scope.native.owner_person_id) {
        assert_eq!(merged["maps"].as_array().unwrap().iter().find(|current| current["id"] == map["id"]).unwrap(), map,
            "old native draft publication preserves current public edits and newly created member maps");
    }
    assert_eq!(read(&first, &target), merged);
    native_authorization::revoke_member(&host, &target, &other_member);
    let removed = part(&merged, &editor.evidence.public_map_id, "Removed member must not write");
    assert!(other.client.pixel_room_mutate(&other.selected(&target), PixelRoomMutation::MapPart { part: removed }).is_err());
    assert_eq!(native_owner::read(&host, "published"), merged);
    let (session, now) = context.session_store.refresh_current_session(&first_session).unwrap();
    assert_eq!(session.session_id, first_session);
    let captured_binding = yichen_server::PostgresPixelRoomStore::new(
        host.app.state::<DesktopPostgresState>().connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap(),
    ).with_snapshot_workspace_liveness().published_world_binding(&ServerPixelRoomSessionRequest {
        workspace_id: session.workspace_id, session_id: session.session_id, member_id: session.member_id,
        session_policy_generation: session.policy_generation,
    }, now).unwrap();
    assert_eq!(captured_binding.owner_person_id(), host.scope.native.owner_person_id);
    assert_eq!(captured_binding.workspace_id(), target);
    assert_eq!(captured_binding.member_id(), member);
    context.page_store.set_content_enabled(&target, "server.pixel_room", false, ipc::unix_time_ms().unwrap()).unwrap();
    let stopped = part(&merged, &editor.evidence.private_map_id, "Stopped publication must not write");
    assert!(first.client.pixel_room_mutate(&first.selected(&target), PixelRoomMutation::MapPart { part: stopped }).is_err());
    assert!(first.client.pixel_room_read(&first.selected(&target), PixelRoomRead::World { byte_offset: 0, max_bytes: 1024,
        expected_revision: None, expected_source_revision: None }).is_err());
    assert_eq!(native_owner::read(&host, "published"), merged);
    stages.mark("old_native_draft_merge_current_member_revocation_and_stopped_publication");

    first.finish(); second.finish(); other.finish(); drop(observer);
    native_owner::assert_retired_scope_cannot_initialize(&host, &captured_binding);
    stages.mark("original_captured_provider_rejects_retired_source_without_sqlite_change");
    other_issuer.finish(); issuer.finish(); drop(context); host.finish();
    stages.mark("all_pixel_owned_resources_returned");
    fs::write(root.join("result.json"), serde_json::to_vec_pretty(&json!({"passed":true,"provider_calls":0,
        "secret_backend":"injected_store","host_wry":true,"client_windows":0,"os_storage_gate":false,"mac_linux_gate":false,
        "actual_ts_editor":editor.evidence,"stdio_requests":editor.request_count,"actual_node_exit":true,
        "same_session_blocked_recovery":true,"same_member_devices_same_room":true,"native_draft_merge":true,
        "captured_retired_source_rejected_without_sqlite_change":true,
        "native_capacity_is_not_membership_capacity":true,"real_network_fault_injection":false})).unwrap()).unwrap();
    println!("thin pixel Host evidence retained: {}", root.display());
}
