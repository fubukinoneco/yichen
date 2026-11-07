// Actual local appearance selection used by the pinned binary caller.
use super::*;

pub(super) struct AppearanceInputs {
    bytes: Vec<u8>,
}

impl AppearanceInputs {
    pub(super) fn new() -> Self {
        let mut state = 0x72e53a91_u32;
        let pixels: Vec<u8> = (0..256 * 256 * 4).map(|_| { state ^= state << 13; state ^= state >> 17; state ^= state << 5; state as u8 }).collect();
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 256, 256);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&pixels).unwrap();
        }
        assert!(bytes.len() > 65_536);
        let workspace = ipc::random_hex(16).unwrap();
        let member = ipc::random_hex(16).unwrap();
        let device = ipc::random_hex(16).unwrap();
        let version = crate::pixel_ai_appearance_cache::digest(&bytes);
        let object = TransferObjectRef { domain: "pixel.appearance".into(), object_id: version.clone(),
            version: version.clone(), binding_generation: 1 };
        let receiver = TransferReceiverIntent { preparation_id: ipc::random_hex(16).unwrap(), device_id: device.clone(),
            storage_owner: ipc::random_hex(16).unwrap(), destination: object.clone() };
        // These values prove static grammar only, not a real receiver intake,
        // authenticated session, native selection or signed receipt.
        let resources = [
            ("appearance-publish", TransferResourceRequest::AppearanceUpload { version: version.clone(),
                asset_id: version.clone(), source: object }),
            ("appearance-receive", TransferResourceRequest::AppearanceDownload { member_id: member.clone(),
                version: version.clone(), asset_id: version.clone(), receiver }),
        ];
        for (label, resource) in resources {
            let operation = operation_digest(&(label, &workspace, &member, &device, &version)).unwrap();
            let action = Action::Enqueue { request: TransferEnqueueRequest { operation_id: operation, chunk_bytes: 65_536, resource } };
            control::request_for_action(&workspace, &ipc::random_hex(16).unwrap(), &action)
                .expect("actual appearance transfer wire builder").validate_wire_size().unwrap();
        }
        Self { bytes }
    }
}

impl NativeApp {
    pub(super) fn local_image(&self, inputs: &AppearanceInputs) -> (Arc<crate::personal_pixel_room::NativePixelAiAppearance>, Vec<u8>) {
        let bytes = inputs.bytes.clone();
        let local = |action: &str, mut arguments: Value| {
            let mutation = ipc::random_hex(16).unwrap();
            arguments["mutation_id"] = json!(mutation);
            let request = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: self.scope.native.personal_workspace_id.clone(),
                content_id: "system.pixel_room".into(), action: action.into(), effect: RemoteRequestEffect::Mutation,
                idempotency_key: Some(mutation), arguments };
            request.validate().expect("synthetic local pixel-room DTO");
            crate::personal_pixel_room::invoke_for_profile(&self.scope.profile, &self.scope.native.owner_person_id,
                "Synthetic owner", &request, &self.app.state::<DesktopBeichenState>(), ipc::unix_time_ms().unwrap()).unwrap().0.data
        };
        let begin = local("pixel_room.image_upload_begin", json!({ "mime_type":"image/png", "display_name":"Synthetic pixels.png",
            "total_byte_length":bytes.len(), "sha256":crate::pixel_ai_appearance_cache::digest(&bytes) }));
        let upload = begin["upload_id"].as_str().unwrap();
        for (part, bytes) in bytes.chunks(16_384).enumerate() {
            local("pixel_room.image_upload_part", json!({"upload_id":upload,"part_index":part,"bytes_base64":Base64UrlUnpadded::encode_string(bytes)}));
        }
        local("pixel_room.image_upload_finish", json!({"upload_id":upload}));
        let initial = crate::personal_pixel_room::pixel_ai_appearance_for_profile(&self.scope.profile, &self.scope.native.owner_person_id).unwrap();
        let request = test_command("personal.pixel_room.ai_avatar.select", "host-select-appearance", json!({
            "person_id":self.scope.native.owner_person_id, "expected_content_version":initial.content_version,
            "mutation_id":ipc::random_hex(16).unwrap(), "character_definition":{
                "id":"synthetic-transfer-character", "ownerId":self.scope.native.owner_person_id, "name":"Synthetic transfer",
                "image":{"kind":"asset","assetRef":begin["asset_id"],"width":256,"height":256} } }));
        let response = tauri::async_runtime::block_on(crate::personal_pixel_room::pixel_ai_avatar_select(self.app.handle().clone(),
            serde_json::from_value(serde_json::to_value(request).unwrap()).unwrap())).unwrap();
        require_success(&response.outcome, "synthetic appearance selection");
        (crate::personal_pixel_room::pixel_ai_appearance_for_profile(&self.scope.profile, &self.scope.native.owner_person_id).unwrap(), bytes)
    }
}

pub(super) fn upload_session_rotation(member: &NativeApp, known: &mut KnownWorkspaceConnection,
    context: &Arc<ServerHostContext>, selected: &crate::personal_pixel_room::NativePixelAiAppearance, bytes: &[u8]) {
    let member_id = &known.member_card.as_ref().unwrap().claims.member_id;
    let manifest = appearance::selected_manifest(selected, &member.scope.native.owner_person_id, member_id).unwrap();
    let asset = &manifest.assets[0];
    let enqueue = Action::Enqueue { request: TransferEnqueueRequest {
        operation_id: ipc::random_hex(32).unwrap(), chunk_bytes: 65_536,
        resource: TransferResourceRequest::AppearanceUpload {
            version: selected.content_version.clone(), asset_id: asset.asset_id.clone(),
            source: TransferObjectRef { domain: "pixel.appearance".into(), object_id: asset.asset_id.clone(),
                version: asset.sha256.clone(), binding_generation: 1 },
        },
    } };
    let result = control::manage(&member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(), known, &member.scope, &enqueue).unwrap();
    let Response::Enqueued { binding: original, ticket: old_ticket, task: admitted } = result.response.unwrap()
        else { panic!("a distinct appearance upload starts in the current session"); };
    let io = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let binary = io.block_on(BinaryDataClient::connect(result.endpoint, &result.pinned, BinaryDataLimits::default())).unwrap();
    let mut range = BinaryRangeRequest { transfer_id: admitted.identity.transfer_id.clone(), object: original.descriptor.sink.clone(),
        direction: TransferDirection::Upload, offset: 0, length: 65_536 };
    let first_digest = crate::pixel_ai_appearance_cache::digest(&bytes[..65_536]);
    assert_eq!(io.block_on(binary.upload(old_ticket.bearer.expose(), &range, &bytes[..65_536], &first_digest)).unwrap(), first_digest);

    // Rotate through the production account caller while the old session is
    // still valid: an old binding must not masquerade as the new caller's ticket.
    let runtime = member.app.state::<DesktopInterconnectState>();
    runtime.invalidate_remote_session(&known.workspace_id).unwrap();
    let (_, _, refreshed) = authenticate_known_workspace_scoped(&member.app.state::<DesktopIdentityState>(),
        &runtime, known, &member.scope).unwrap();
    WorkspaceConnectionStore::replace_if_current(&member.scope.profile, known, refreshed.clone()).unwrap();
    *known = refreshed;
    runtime.drain_owned_source_work(Duration::from_secs(60)).unwrap();
    let current = runtime.cached_remote_session(&known.workspace_id, &member.scope.native.owner_person_id,
        &member.scope.native.device_id, &context.license.claims.tls_certificate_sha256, ipc::unix_time_ms().unwrap()).unwrap().unwrap();
    context.session_store.refresh_current_session(&original.context.session_binding).unwrap();
    assert_ne!(current.session_id, original.context.session_binding);
    let Response::Task { task: repeated, .. } = member.action(known, enqueue).unwrap()
        else { panic!("repeated appearance intake must not return an old-session ticket"); };
    assert_eq!(repeated.identity, admitted.identity);
    assert_eq!(repeated.accepted_sequence, admitted.accepted_sequence);
    assert_eq!(repeated.verified_bytes, 65_536);
    let Response::Ticket { binding, ticket } = member.action(known, Action::RenewTicket { identity: admitted.identity.clone() }).unwrap()
        else { panic!("the original active upload rebinds to the current authenticated session"); };
    assert_eq!(binding.descriptor, original.descriptor);
    assert_eq!(binding.context.actor, original.context.actor);
    assert_eq!(binding.context.connection_epoch, original.context.connection_epoch);
    assert_eq!(binding.context.session_binding, current.session_id);
    assert_ne!(ticket.ticket_id, old_ticket.ticket_id);
    range.offset = 65_536;
    let second = &bytes[65_536..131_072];
    let second_digest = crate::pixel_ai_appearance_cache::digest(second);
    let denied = io.block_on(binary.upload(old_ticket.bearer.expose(), &range, second, &second_digest)).unwrap_err();
    assert!(matches!(denied, yichen_interconnect::binary_data::BinaryDataError::Unauthorized
        | yichen_interconnect::binary_data::BinaryDataError::Revoked), "old appearance ticket survived rebind: {denied:?}");
    assert_eq!(io.block_on(binary.upload(ticket.bearer.expose(), &range, second, &second_digest)).unwrap(), second_digest);
    let continued = task(member.action(known, Action::Query { identity: admitted.identity.clone() }).unwrap());
    assert_eq!(continued.verified_bytes, 131_072);
    assert_eq!(continued.accepted_sequence, admitted.accepted_sequence);
    let paused = task(member.action(known, Action::Pause { identity: admitted.identity, expected_revision: continued.revision }).unwrap());
    assert_eq!(paused.state, UnifiedTransferState::Paused);
    drop(binary);
    drop(io);
}
