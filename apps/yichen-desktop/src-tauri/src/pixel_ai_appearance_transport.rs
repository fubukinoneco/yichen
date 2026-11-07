use super::*;
use crate::pixel_ai_appearance_cache::PART_BYTES;
use crate::server_pixel_room_appearance as appearance;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::OnceLock;

const MAX_IN_FLIGHT: usize = 2;
const MAX_PENDING: usize = 128;
struct SyncJob {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    workspace: String,
    key: String,
    activity: RegisteredSourceWork,
}
#[derive(Default)]
struct SyncQueue {
    keys: BTreeSet<String>,
    jobs: std::collections::VecDeque<SyncJob>,
}
static QUEUE: OnceLock<Arc<(Mutex<SyncQueue>, std::sync::Condvar)>> = OnceLock::new();

/// Appearance errors are isolated from the connection worker and its acknowledgements.
pub(super) fn schedule(app: &AppHandle, workspace_id: &str) {
    if app.state::<DesktopInterconnectState>().keepalive_stopped.load(Ordering::Acquire) { return; }
    let identity = app.state::<DesktopIdentityState>();
    let Ok(Some(scope)) = identity.authenticated_interconnect_scope() else {
        return;
    };
    schedule_with_scope(app, workspace_id, scope);
}

pub(super) fn schedule_with_scope(
    app: &AppHandle,
    workspace_id: &str,
    scope: AuthenticatedInterconnectScope,
) {
    let runtime = app.state::<DesktopInterconnectState>();
    let Ok(activity) = runtime.register_owned_source_work() else { return; };
    let identity = app.state::<DesktopIdentityState>();
    if identity.check_interconnect_scope(&scope).is_err() {
        return;
    }
    let key = remote_session_key(
        workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
    );
    let queue = QUEUE.get_or_init(|| {
        let queue = Arc::new((Mutex::new(SyncQueue::default()), std::sync::Condvar::new()));
        for index in 0..MAX_IN_FLIGHT {
            let queue = Arc::clone(&queue);
            let _ = thread::Builder::new()
                .name(format!("pixel-ai-appearance-sync-{index}"))
                .spawn(move || {
                    loop {
                        let Ok(mut queued) = queue.0.lock() else {
                            return;
                        };
                        while queued.jobs.is_empty() {
                            queued = match queue.1.wait(queued) {
                                Ok(queued) => queued,
                                Err(_) => return,
                            };
                        }
                        let Some(job) = queued.jobs.pop_front() else {
                            continue;
                        };
                        drop(queued);
                        // First authentication can precede committing its local connection card.
                        if !job.app.state::<DesktopInterconnectState>().keepalive_stopped.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_secs(2));
                            let started = Instant::now();
                            let result = synchronize(&job.app, &job.scope, &job.workspace, &job.key);
                            crate::interconnect_debug::record("pixel_ai.appearance_sync", result.err(),
                                started.elapsed().as_millis() as u64, None, None);
                            #[cfg(test)]
                            if let Err(code) = result { eprintln!("appearance sync finished: {code}"); }
                        }
                        if let Ok(mut queued) = queue.0.lock() {
                            queued.keys.remove(&job.key);
                        }
                    }
                });
        }
        queue
    });
    let Ok(mut queued) = queue.0.lock() else {
        return;
    };
    if runtime.keepalive_stopped.load(Ordering::Acquire) { return; }
    if queued.keys.contains(&key) || queued.keys.len() >= MAX_PENDING {
        return;
    }
    queued.keys.insert(key.clone());
    queued.jobs.push_back(SyncJob {
        app: app.clone(),
        scope,
        workspace: workspace_id.to_owned(),
        key,
        activity,
    });
    queue.1.notify_one();
}

pub(super) fn discard_pending_for_app(runtime: &DesktopInterconnectState) {
    let Some(queue) = QUEUE.get() else { return; };
    let Ok(mut queued) = queue.0.lock() else { return; };
    let SyncQueue { keys, jobs } = &mut *queued;
    jobs.retain(|job| {
        if job.activity.belongs_to(runtime) {
            keys.remove(&job.key);
            false
        } else { true }
    });
}

fn synchronize(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    key: &str,
) -> Result<(), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let runtime = app.state::<DesktopInterconnectState>();
    require_intent(&identity, &runtime, scope, workspace, key)?;
    let mut known = WorkspaceConnectionStore::load(&scope.profile)?
        .into_iter()
        .find(|entry| entry.kind == WorkspaceEntryKind::Server && entry.workspace_id == workspace)
        .ok_or("workspace.remote_projection_unavailable")?;
    let selected = crate::personal_pixel_room::pixel_ai_appearance_for_profile(
        &scope.profile,
        &scope.native.owner_person_id,
    )?;
    let probe = invoke(
        &identity,
        &runtime,
        scope,
        &mut known,
        appearance::OWN_PROBE,
        json!({"content_version":selected.content_version}),
        RemoteRequestEffect::ReadOnly,
    )?;
    let card = known
        .member_card
        .as_ref()
        .ok_or("server.membership_required")?;
    let member = probe["member_id"]
        .as_str()
        .ok_or("pixel_room.appearance_invalid")?;
    let person = probe["person_id"]
        .as_str()
        .ok_or("pixel_room.appearance_invalid")?;
    if member != card.claims.member_id || person != card.claims.person_id {
        return Err("remote.resource_binding_invalid");
    }
    if probe["unchanged"] == true {
        return Ok(());
    }
    let expected_version = probe["content_version"].as_str().map(str::to_owned);
    let manifest = appearance::selected_manifest(&selected, person, member)?;
    let encoded = manifest.encoded()?;
    let mut fragments = Vec::new();
    let mut offset = 0;
    while offset < encoded.len() {
        let (start, end) = appearance::text_range(&encoded, offset, PART_BYTES)?;
        fragments.push(&encoded[start..end]);
        offset = end;
    }
    let mut missing = Vec::new();
    for (index, fragment) in fragments.iter().enumerate() {
        require_intent(&identity, &runtime, scope, workspace, key)?;
        let response = invoke(
            &identity,
            &runtime,
            scope,
            &mut known,
            appearance::PUBLISH_PART,
            json!({
                "content_version":selected.content_version,"part_index":index,"part_count":fragments.len(),"total_byte_length":encoded.len(),"fragment":fragment,
            }),
            RemoteRequestEffect::Mutation,
        )?;
        if response["complete"] == true {
            missing = response["missing_asset_ids"]
                .as_array()
                .ok_or("pixel_room.appearance_invalid")?
                .iter()
                .map(|id| {
                    id.as_str()
                        .map(str::to_owned)
                        .ok_or("pixel_room.appearance_invalid")
                })
                .collect::<Result<_, _>>()?;
        }
    }
    let unique: BTreeSet<_> = missing.iter().collect();
    if unique.len() != missing.len() || missing.len() > manifest.assets.len() {
        return Err("pixel_room.appearance_invalid");
    }
    for id in missing {
        let asset = manifest.asset(&id)?;
        require_intent(&identity, &runtime, scope, workspace, key)?;
        super::appearance_binary_client::upload_selected_asset(
            &identity, &runtime, &app.state::<DesktopTransferHostState>().scheduler(),
            scope, &mut known, &selected, member, asset,
        )?;
    }
    require_intent(&identity, &runtime, scope, workspace, key)?;
    if crate::personal_pixel_room::pixel_ai_appearance_for_profile(
        &scope.profile,
        &scope.native.owner_person_id,
    )?
    .content_version
        != selected.content_version
    {
        return Err("pixel_room.appearance_selection_changed");
    }
    invoke(
        &identity,
        &runtime,
        scope,
        &mut known,
        appearance::PUBLISH_COMMIT,
        json!({"content_version":selected.content_version,"expected_version":expected_version}),
        RemoteRequestEffect::Mutation,
    )?;
    Ok(())
}

fn require_intent(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    workspace: &str,
    key: &str,
) -> Result<(), &'static str> {
    if runtime.keepalive_stopped.load(Ordering::Acquire) { return Err("interconnect.runtime_stopped"); }
    identity.check_interconnect_scope(scope)?;
    if key != remote_session_key(workspace, &scope.native.owner_person_id, &scope.native.device_id)
        || !runtime.client_sessions.connected_workspaces(&scope.native.owner_person_id,
            &scope.native.device_id)?.iter().any(|connected| connected == workspace)
    {
        return Err("remote.request_context_changed");
    }
    if runtime.keepalive_stopped.load(Ordering::Acquire) {
        return Err("remote.request_context_changed");
    }
    Ok(())
}
fn invoke(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    operation: &str,
    arguments: Value,
    effect: RemoteRequestEffect,
) -> Result<Value, &'static str> {
    let resource = WorkspaceRemoteResourceRequest {
        workspace_id: known.workspace_id.clone(),
        content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
        operation: operation.to_owned(),
        effect,
        idempotency_key: if effect == RemoteRequestEffect::Mutation {
            Some(ipc::random_hex(16)?)
        } else {
            None
        },
        arguments,
    };
    let result = invoke_known_server_resource_scoped(identity, runtime, known, resource, scope)?;
    identity.check_interconnect_scope(scope)?;
    if let Some(update) = result.projection_update {
        crate::interconnect_runtime::commit_authenticated_connection(
            identity, runtime, scope, Some(known),
            update.updated_connection.clone(),
            update.selected_locator.as_ref(),
        )?;
        *known = update.updated_connection;
    }
    Ok(result
        .resource_result
        .map_err(|error| map_remote_failure(&error.code))?
        .data)
}

pub(crate) fn prepare_cached_read(
    profile: &yichen_identity::IdentityLocalProfile,
    resource: &mut WorkspaceRemoteResourceRequest,
) -> Result<(), &'static str> {
    if !matches!(
        resource.operation.as_str(),
        appearance::MANIFEST_READ | appearance::ASSET_READ
    ) {
        return Ok(());
    }
    let member = resource.arguments["member_id"]
        .as_str()
        .ok_or("remote.capability_arguments_invalid")?;
    let version = resource.arguments["content_version"]
        .as_str()
        .ok_or("remote.capability_arguments_invalid")?;
    let cache = appearance::cache_for_profile(profile)?;
    let scope = format!("received:{}", resource.workspace_id);
    let Ok(manifest) = cache.manifest(&scope, member, version) else {
        return Ok(());
    };
    if resource.operation == appearance::MANIFEST_READ {
        resource.arguments["known_version"] = json!(version);
    } else {
        let asset = manifest.asset(
            resource.arguments["asset_id"]
                .as_str()
                .ok_or("remote.capability_arguments_invalid")?,
        )?;
        if !cache.has_blob(asset)? {
            let selected = crate::personal_pixel_room::default_pixel_ai_appearance_for_profile(
                profile,
                profile.person_id().as_str(),
            )?;
            appearance::warm_matching_assets(&cache,&selected,&manifest)?;
        }
        if cache.has_blob(asset)? {
            resource.arguments["known_sha256"] = json!(asset.sha256);
        }
    }
    Ok(())
}

pub(crate) fn finish_cached_read(
    profile: &yichen_identity::IdentityLocalProfile,
    resource: &WorkspaceRemoteResourceRequest,
    result: &mut WorkspaceRemoteResourceResult,
) -> Result<(), &'static str> {
    if !matches!(
        resource.operation.as_str(),
        appearance::MANIFEST_READ | appearance::ASSET_READ
    ) {
        return Ok(());
    }
    let cache = appearance::cache_for_profile(profile)?;
    finish_cached_read_with_cache(&cache, resource, result)
}

fn finish_cached_read_with_cache(
    cache: &crate::pixel_ai_appearance_cache::AppearanceCache,
    resource: &WorkspaceRemoteResourceRequest,
    result: &mut WorkspaceRemoteResourceResult,
) -> Result<(), &'static str> {
    if resource.content_id != result.content_id || resource.operation != result.operation {
        return Err("remote.resource_response_binding_invalid");
    }
    let scope = format!("received:{}", resource.workspace_id);
    let member = resource.arguments["member_id"]
        .as_str()
        .ok_or("remote.capability_arguments_invalid")?;
    let version = resource.arguments["content_version"]
        .as_str()
        .ok_or("remote.capability_arguments_invalid")?;
    if result.data["member_id"] != member || result.data["content_version"] != version {
        return Err("remote.resource_response_binding_invalid");
    }
    let cached = result.data["cached"]
        .as_bool()
        .ok_or("remote.resource_response_invalid")?;
    if resource.operation == appearance::MANIFEST_READ {
        let offset = resource.arguments["byte_offset"]
            .as_u64()
            .ok_or("remote.capability_arguments_invalid")? as usize;
        let max = resource.arguments["max_bytes"]
            .as_u64()
            .ok_or("remote.capability_arguments_invalid")? as usize;
        let total = result.data["total_byte_length"]
            .as_u64()
            .ok_or("remote.resource_response_invalid")? as usize;
        let person = result.data["person_id"]
            .as_str()
            .ok_or("remote.resource_response_invalid")?;
        if cached {
            let manifest = cache.manifest(&scope, member, version)?;
            manifest.validate(version, person)?;
            let encoded = manifest.encoded()?;
            let (_, end) = appearance::text_range(&encoded, offset, max)?;
            if total != encoded.len()
                || result.data["byte_offset"] != offset
                || result.data["next_byte_offset"] != end
                || result.data["eof"] != (end == total)
            {
                return Err("remote.resource_response_invalid");
            }
            result.data["fragment"] = json!(&encoded[offset..end]);
            result.data["network_manifest_bytes"] = json!(0);
        } else {
            let fragment = result.data["fragment"]
                .as_str()
                .ok_or("remote.resource_response_invalid")?;
            let end = offset
                .checked_add(fragment.len())
                .ok_or("remote.resource_response_invalid")?;
            if max == 0
                || max > PART_BYTES
                || fragment.len() > max
                || total == 0
                || total > crate::pixel_ai_appearance_cache::MANIFEST_MAX_BYTES
                || result.data["byte_offset"] != offset
                || result.data["next_byte_offset"] != end
                || end > total
                || result.data["eof"] != (end == total)
                || (fragment.is_empty() && end != total)
            {
                return Err("remote.resource_response_invalid");
            }
            if !fragment.is_empty() {
                cache.receive_manifest_part(
                    &scope, member, person, version, offset, fragment, total,
                )?;
            }
            result.data["network_manifest_bytes"] = json!(fragment.len());
        }
        result.data["cache_hit"] = result.data["cached"].clone();
        result.data["cached"] = json!(false);
    } else {
        let request: appearance::AssetRead = serde_json::from_value(resource.arguments.clone())
            .map_err(|_| "remote.capability_arguments_invalid")?;
        let manifest = cache.manifest(&scope, member, version)?;
        let asset = manifest.asset(&request.asset_id)?;
        if result.data["sha256"] != asset.sha256
            || result.data["byte_length"] != asset.byte_length
            || result.data["asset_id"] != asset.asset_id
        {
            return Err("remote.resource_response_binding_invalid");
        }
        if cached {
            result.data["range"] =
                cache.read_blob(asset, request.byte_offset, request.max_bytes)?;
            result.data["network_asset_bytes"] = result.data["binary_network_asset_bytes"].as_u64().map_or(json!(0), |bytes| json!(bytes));
        } else {
            let range = &result.data["range"];
            if range["asset_id"] != request.asset_id || range["byte_offset"] != request.byte_offset
            {
                return Err("remote.resource_response_binding_invalid");
            }
            let bytes = base64ct::Base64UrlUnpadded::decode_vec(
                range["bytes_base64"]
                    .as_str()
                    .ok_or("remote.resource_response_invalid")?,
            )
            .map_err(|_| "remote.resource_response_invalid")?;
            let end = request
                .byte_offset
                .checked_add(bytes.len() as u64)
                .ok_or("remote.resource_response_invalid")?;
            if request.max_bytes == 0
                || request.max_bytes as usize > PART_BYTES
                || bytes.len() > request.max_bytes as usize
                || end > asset.byte_length
                || range["next_byte_offset"] != end
                || range["eof"] != (end == asset.byte_length)
                || (bytes.is_empty() && end != asset.byte_length)
            {
                return Err("remote.resource_response_invalid");
            }
            if !bytes.is_empty() {
                cache.receive_asset_part(
                    &scope,
                    member,
                    version,
                    &request.asset_id,
                    request.byte_offset,
                    range["bytes_base64"]
                        .as_str()
                        .ok_or("remote.resource_response_invalid")?,
                )?;
            }
            result.data["network_asset_bytes"] = json!(bytes.len());
        }
        result.data["cache_hit"] = result.data["cached"].clone();
        result.data["cached"] = json!(false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel_ai_appearance_cache::{AppearanceCache, AppearanceManifest, digest};
    use yichen_contracts::{
        ServerPixelRoomAssetKind, ServerPixelRoomAssetMetadata, ServerPixelRoomAssetPurpose,
        ServerPixelRoomAssetState,
    };

    struct Fixture {
        cache: AppearanceCache,
        directory: std::path::PathBuf,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.directory.parent() == Some(std::env::temp_dir().as_path())
                && self.directory.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-appearance-proxy-test-")
                })
            {
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }
    }
    #[test]
    fn personal_pixel_room_appearance_cached_ack_fills_only_the_exact_verified_source_with_zero_network_asset_bytes()
     {
        let directory = std::env::temp_dir().join(format!(
            "yichen-appearance-proxy-test-{}-{}",
            std::process::id(),
            ipc::random_hex(8).expect("nonce")
        ));
        let fixture = Fixture {
            cache: AppearanceCache::new(&directory).expect("cache"),
            directory,
        };
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .expect("PNG header")
                .write_image_data(&[255; 16])
                .expect("pixels");
        }
        let member = "1".repeat(32);
        let workspace = "2".repeat(32);
        let person = "3".repeat(64);
        let asset = ServerPixelRoomAssetMetadata {
            asset_id: digest(&bytes)[..32].to_owned(),
            owner_member_id: member.clone(),
            purpose: ServerPixelRoomAssetPurpose::Material,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "test.png".to_owned(),
            byte_length: bytes.len() as u64,
            sha256: digest(&bytes),
            state: ServerPixelRoomAssetState::Ready,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let manifest = AppearanceManifest {
            character: json!({"id":"test-ai","ownerId":person,"name":"Test AI","image":{"kind":"asset","assetRef":asset.asset_id,"width":2,"height":2}}),
            assets: vec![asset.clone()],
        };
        let version = yichen_server::compute_pixel_ai_appearance_version(
            &manifest.character,
            &manifest.assets,
        )
        .expect("version");
        fixture
            .cache
            .put_manifest(
                &format!("received:{workspace}"),
                &member,
                &version,
                &person,
                "received",
                &manifest,
            )
            .expect("received manifest");
        fixture
            .cache
            .put_blob(&asset, &bytes)
            .expect("verified cached PNG");
        let resource = WorkspaceRemoteResourceRequest {
            workspace_id: workspace,
            content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.to_owned(),
            operation: appearance::ASSET_READ.to_owned(),
            effect: RemoteRequestEffect::ReadOnly,
            idempotency_key: None,
            arguments: json!({"member_id":member,"content_version":version,"asset_id":asset.asset_id,"byte_offset":0,"max_bytes":PART_BYTES,"known_sha256":asset.sha256}),
        };
        let ack = WorkspaceRemoteResourceResult {
            content_id: resource.content_id.clone(),
            operation: resource.operation.clone(),
            data: json!({"member_id":member,"content_version":version,"asset_id":asset.asset_id,"sha256":asset.sha256,"byte_length":asset.byte_length,"cached":true,"range":null}),
        };
        let mut filled = ack.clone();
        finish_cached_read_with_cache(&fixture.cache, &resource, &mut filled)
            .expect("small authenticated ACK plus local PNG");
        assert_eq!(filled.data["network_asset_bytes"], 0);
        assert_eq!(filled.data["cache_hit"], true);
        assert_eq!(
            base64ct::Base64UrlUnpadded::decode_vec(
                filled.data["range"]["bytes_base64"]
                    .as_str()
                    .expect("range")
            )
            .expect("decode"),
            bytes
        );
        let mut wrong = ack.clone();
        wrong.data["member_id"] = json!("4".repeat(32));
        assert_eq!(
            finish_cached_read_with_cache(&fixture.cache, &resource, &mut wrong).err(),
            Some("remote.resource_response_binding_invalid")
        );
        let mut other_scope = resource.clone();
        other_scope.workspace_id = "5".repeat(32);
        assert_eq!(
            finish_cached_read_with_cache(&fixture.cache, &other_scope, &mut ack.clone()).err(),
            Some("pixel_room.appearance_not_published")
        );
        let mut wrong_version = ack;
        wrong_version.data["content_version"] = json!("6".repeat(64));
        assert_eq!(
            finish_cached_read_with_cache(&fixture.cache, &resource, &mut wrong_version).err(),
            Some("remote.resource_response_binding_invalid")
        );
    }

    #[test]
    fn personal_pixel_room_appearance_utf8_ranges_and_capabilities_preserve_narrow_read_write_boundaries()
     {
        let text = "\u{5317}".repeat(6_000);
        let (_, end) = appearance::text_range(&text, 0, PART_BYTES).expect("UTF8 range");
        assert_eq!(end, PART_BYTES - 1);
        assert!(text.is_char_boundary(end));
        assert!(appearance::text_range(&text, 1, PART_BYTES).is_err());
        for operation in [
            appearance::DESCRIBE,
            appearance::MANIFEST_READ,
            appearance::ASSET_READ,
            appearance::OWN_PROBE,
        ] {
            assert_eq!(
                crate::remote_capability_adapter::remote_pixel_room_resource_required_capability(
                    operation
                )
                .expect("read capability"),
                "pixel_room.read"
            );
            assert_eq!(
                crate::remote_capability_adapter::remote_pixel_room_resource_effect(operation)
                    .expect("read effect"),
                RemoteRequestEffect::ReadOnly
            );
        }
        for operation in [
            appearance::PUBLISH_PART,
            appearance::PUBLISH_CHUNK,
            appearance::PUBLISH_COMMIT,
        ] {
            assert_eq!(
                crate::remote_capability_adapter::remote_pixel_room_resource_required_capability(
                    operation
                )
                .expect("self appearance capability"),
                "pixel_room.appearance.write"
            );
            assert_eq!(
                crate::remote_capability_adapter::remote_pixel_room_resource_effect(operation)
                    .expect("write effect"),
                RemoteRequestEffect::Mutation
            );
        }
    }
}
