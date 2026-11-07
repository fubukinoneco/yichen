use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use base64ct::{Base64UrlUnpadded, Encoding};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, IdempotencyResultOrigin, RemoteRequestEffect,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
};
use yichen_identity::IdentityLocalProfile;
use yichen_runtime::{ProcessHealth, ProcessPhase};
use yichen_server::{
    collect_pixel_room_world_asset_refs,
    validate_pixel_room_shared_world_structure, validate_pixel_room_world_document,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::DesktopBeichenState;
use crate::ipc;

#[path = "personal_device_projection.rs"]
mod device_projection;
pub(crate) use device_projection::{
    invoke as invoke_device_projection, is_projection_action, required_projection_capability,
};

#[path = "personal_pixel_room_publication.rs"]
mod publication;
pub(crate) use publication::{PublicationProvider, PublishedRoomSnapshot, publication_provider};
#[path = "personal_pixel_room_shared/mod.rs"]
mod shared;
pub(crate) use shared::{SharedMapAbort, SharedMapPart, SharedRoomCall, SharedRoomProvider, map_write_binding};
pub(crate) use shared::provider as shared_room_provider;
#[path = "personal_pixel_beichen_position.rs"]
mod beichen_position;
#[path = "personal_pixel_sources.rs"]
mod personal_sources;
pub(crate) use personal_sources::{PersonalPixelProjectionProvider,personal_pixel_projection_provider,initialize_personal_source_position};
pub(crate) use personal_sources::{PersonalAppearanceProjectionSource,PersonalAppearanceProjectionProvider,
    personal_appearance_projection_provider,is_personal_appearance_read,PersonalAppearanceAssetRead,PersonalAppearanceSourceRead,
    PERSONAL_DESCRIBE,PERSONAL_MANIFEST_READ,PERSONAL_ASSET_READ};
pub(crate) use beichen_position::invoke_with_guard as invoke_for_profile_with_room_command_guard;
#[path = "personal_pixel_ai_avatar.rs"]
mod ai_avatar;
pub use ai_avatar::{__cmd__pixel_ai_avatar_read, __cmd__pixel_ai_avatar_select};
pub use ai_avatar::{
    __tauri_command_name_pixel_ai_avatar_read, __tauri_command_name_pixel_ai_avatar_select,
};
pub(crate) use ai_avatar::{
    NativePixelAiAppearance, default_pixel_ai_appearance_for_profile,
    pixel_ai_appearance_for_profile,
    with_pixel_ai_appearance_version,
};
pub use ai_avatar::{pixel_ai_avatar_read, pixel_ai_avatar_select};

pub(crate) const COMMAND: &str = "personal.pixel_room.invoke";
const WORLD_MAX_BYTES: usize = 2 * 1024 * 1024;
const WORLD_FRAGMENT_BYTES: usize = 32 * 1024;
const IMAGE_MAX_BYTES: usize = 16 * 1024 * 1024;
const IMAGE_FRAGMENT_BYTES: usize = 16 * 1024;
const IMAGE_QUOTA_BYTES: i64 = 256 * 1024 * 1024;
const TRANSFER_TTL_MS: u64 = 60 * 60 * 1_000;
const REPLAY_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const REPLAY_LIMIT: i64 = 32_768;
const UNREFERENCED_ASSET_GRACE_MS: u64 = 24 * 60 * 60 * 1_000;
const TEMPLATE: &str =
    include_str!("../../../yichen-desktop-ui/src/modules/pixel-room/world-template.json");

const SCHEMA: &str = r#"
CREATE TABLE documents (channel TEXT PRIMARY KEY CHECK(channel IN ('draft','published')), revision INTEGER NOT NULL CHECK(revision>=0), world_json TEXT NOT NULL CHECK(length(CAST(world_json AS BLOB))<=2097152));
CREATE TABLE world_uploads (upload_id TEXT PRIMARY KEY, mode TEXT NOT NULL, expected_revision INTEGER NOT NULL, part_count INTEGER NOT NULL CHECK(part_count BETWEEN 1 AND 128), total_bytes INTEGER NOT NULL CHECK(total_bytes BETWEEN 1 AND 2097152), received_parts INTEGER NOT NULL DEFAULT 0, received_bytes INTEGER NOT NULL DEFAULT 0, expires_ms INTEGER NOT NULL);
CREATE TABLE world_parts (upload_id TEXT NOT NULL REFERENCES world_uploads(upload_id) ON DELETE CASCADE, part_index INTEGER NOT NULL, fragment TEXT NOT NULL CHECK(length(CAST(fragment AS BLOB))<=32768), PRIMARY KEY(upload_id,part_index));
CREATE TABLE assets (asset_id TEXT PRIMARY KEY, mime_type TEXT NOT NULL, display_name TEXT NOT NULL, total_bytes INTEGER NOT NULL CHECK(total_bytes BETWEEN 1 AND 16777216), created_ms INTEGER NOT NULL, bytes BLOB NOT NULL, lease_expires_ms INTEGER);
CREATE TABLE image_uploads (upload_id TEXT PRIMARY KEY, asset_id TEXT NOT NULL UNIQUE, mime_type TEXT NOT NULL, display_name TEXT NOT NULL, total_bytes INTEGER NOT NULL CHECK(total_bytes BETWEEN 1 AND 16777216), sha256 TEXT NOT NULL, received_parts INTEGER NOT NULL DEFAULT 0, received_bytes INTEGER NOT NULL DEFAULT 0, created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL);
CREATE TABLE image_parts (upload_id TEXT NOT NULL REFERENCES image_uploads(upload_id) ON DELETE CASCADE, part_index INTEGER NOT NULL, bytes BLOB NOT NULL CHECK(length(bytes)<=16384), PRIMARY KEY(upload_id,part_index));
CREATE TABLE replays (mutation_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, result_json TEXT NOT NULL, expires_ms INTEGER NOT NULL);
CREATE TABLE ai_avatar_selection (singleton INTEGER PRIMARY KEY CHECK(singleton=1), content_version TEXT NOT NULL, character_json TEXT NOT NULL CHECK(length(CAST(character_json AS BLOB))<=2097152));
CREATE TABLE beichen_placement(singleton INTEGER PRIMARY KEY CHECK(singleton=1),presence_json TEXT NOT NULL CHECK(length(CAST(presence_json AS BLOB))<=4096),updated_ms INTEGER NOT NULL CHECK(updated_ms>0));
PRAGMA user_version=4;
"#;

#[derive(Clone)]
struct Source {
    owner_id: String,
    owner_name: String,
    workspace_id: String,
    directory: PathBuf,
}

pub(crate) fn is_room_action(content_id: &str, action: &str) -> bool {
    content_id == "system.pixel_room"
        && matches!(
            action,
            "pixel_room.source"
                | "pixel_room.activity"
                | "pixel_room.world_read"
                | "pixel_room.world_write_part"
                | "pixel_room.world_upload_abort"
                | "pixel_room.image_upload_begin"
                | "pixel_room.image_upload_part"
                | "pixel_room.image_upload_finish"
                | "pixel_room.image_read"
                | "pixel_room.image_upload_abort"
                | "pixel_room.ai_avatar_read"
                | "pixel_room.beichen_position_read"
                | "pixel_room.beichen_position_command"
                | "pixel_room.personal_sources"
        )
}

#[tauri::command]
pub async fn personal_pixel_room_invoke(
    app: AppHandle,
    request: CommandEnvelope<WorkspaceRemoteCapabilityInvokeRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let (result, _) = if personal_sources::is_native_action(&request.payload.action) {
            personal_sources::invoke_native(&app,&scope,&request.payload,ipc::unix_time_ms()?)?
        } else { invoke_for_profile_with_room_command_guard(
            &app,
            &scope,
            &scope.profile,
            &request.payload,
            &app.state::<DesktopBeichenState>(),
            ipc::unix_time_ms()?,
        )? };
        identity.check_interconnect_scope(&scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "pixel_room.worker_failed")?
}

pub(crate) fn invoke_for_profile(
    profile: &IdentityLocalProfile,
    owner_id: &str,
    owner_name: &str,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    beichen: &DesktopBeichenState,
    now: u64,
) -> Result<
    (
        WorkspaceRemoteCapabilityInvokeResult,
        Option<IdempotencyResultOrigin>,
    ),
    &'static str,
> {
    invoke_for_profile_with_position_revision(
        profile, owner_id, owner_name, request, beichen, now, None, None,
    )
}

fn invoke_for_profile_with_position_revision(
    profile: &IdentityLocalProfile,
    owner_id: &str,
    owner_name: &str,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    beichen: &DesktopBeichenState,
    now: u64,
    expected_position_revision: Option<u64>,
    native_roster:Option<&yichen_contracts::PdiPersonalRosterV1>,
) -> Result<
    (
        WorkspaceRemoteCapabilityInvokeResult,
        Option<IdempotencyResultOrigin>,
    ),
    &'static str,
> {
    request
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if profile.person_id().as_str() != owner_id
        || profile.personal_workspace_id() != request.workspace_id
    {
        return Err("pixel_room.owner_mismatch");
    }
    let source = Source {
        owner_id: owner_id.to_owned(),
        owner_name: owner_name.to_owned(),
        workspace_id: profile.personal_workspace_id().to_owned(),
        directory: profile
            .paths()
            .personal_workspace_directory()
            .join("pixel-room"),
    };
    let projection = if request.action == "pixel_room.activity" {
        let mut projection = activity_projection(beichen, now)?;
        if let Some(activity) =
            beichen.activity_snapshot(owner_id, profile.personal_workspace_id())?
        {
            use yichen_contracts::{
                BeichenActivityChannel as Channel, BeichenActivityPhase as Phase,
            };
            let label = activity
                .channels
                .iter()
                .find(|item| {
                    matches!(
                        item.channel,
                        Channel::Native | Channel::PersonalFramework | Channel::ServerFramework
                    )
                })
                .map(|item| match item.phase {
                    Phase::Queued => "等待处理",
                    Phase::Thinking => "思考中",
                    Phase::Tool => "使用工具中",
                    Phase::Responding => "回复中",
                    Phase::Waiting => "等待输入",
                })
                .or_else(|| {
                    activity
                        .channels
                        .iter()
                        .any(|item| item.channel == Channel::Qq)
                        .then_some("正在聊 QQ")
                })
                .or_else(|| (!activity.channels.is_empty()).then_some("工作中"));
            if let Some(label) = label {
                projection = json!({"updatedAtUnixMs":activity.updated_at_unix_ms,"user":null,
                    "beichen":{"state":"working","statusText":label}});
            }
        }
        projection
    } else {
        Value::Null
    };
    let (data, origin) = invoke_source_with_native_roster(
        &source,
        request,
        projection,
        now,
        expected_position_revision,
        native_roster,
    )?;
    Ok((
        WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data,
        },
        origin,
    ))
}

fn invoke_source(
    source: &Source,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    activity: Value,
    now: u64,
) -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    invoke_source_with_position_revision(source, request, activity, now, None)
}

fn invoke_source_with_position_revision(
    source: &Source,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    activity: Value,
    now: u64,
    expected_position_revision: Option<u64>,
) -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    invoke_source_with_native_roster(source,request,activity,now,expected_position_revision,None)
}

fn invoke_source_with_native_roster(
    source:&Source,request:&WorkspaceRemoteCapabilityInvokeRequest,activity:Value,now:u64,expected_position_revision:Option<u64>,
    native_roster:Option<&yichen_contracts::PdiPersonalRosterV1>,
) -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    if !is_room_action(&request.content_id, &request.action)
        || source.workspace_id != request.workspace_id
        || now == 0
    {
        return Err("pixel_room.operation_unsupported");
    }
    let readonly = matches!(
        request.action.as_str(),
        "pixel_room.source"
            | "pixel_room.activity"
            | "pixel_room.world_read"
            | "pixel_room.image_read"
            | "pixel_room.ai_avatar_read"
            | "pixel_room.beichen_position_read"
    );
    if request.effect
        != if readonly {
            RemoteRequestEffect::ReadOnly
        } else {
            RemoteRequestEffect::Mutation
        }
    {
        return Err("remote.capability_effect_mismatch");
    }
    if request.action == "pixel_room.activity" {
        empty_arguments(&request.arguments)?;
        return Ok((json!({"projection":activity}), None));
    }
    if request.action == "pixel_room.ai_avatar_read" {
        empty_arguments(&request.arguments)?;
        return Ok((ai_avatar::read_for_source(source)?.response(), None));
    }
    if request.action == "pixel_room.beichen_position_read" {
        empty_arguments(&request.arguments)?;
        return Ok((beichen_position::read(source)?, None));
    }
    if request.action == "pixel_room.image_read" {
        let range: ReadImage = decode(&request.arguments)?;
        if let Some(result) = ai_avatar::read_default_image(&range)? {
            return Ok((result, None));
        }
    }
    let mut connection = open_store(&source.directory)?;
    if readonly {
        let result = match request.action.as_str() {
            "pixel_room.source" => {
                empty_arguments(&request.arguments)?;
                source_info(&connection, source)
            }
            "pixel_room.world_read" => read_world(&connection, source, decode(&request.arguments)?),
            "pixel_room.image_read" => read_image(&connection, decode(&request.arguments)?),
            _ => Err("pixel_room.operation_unsupported"),
        }?;
        return Ok((result, None));
    }
    let (mutation_id, fingerprint) = mutation_identity(request)?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| "pixel_room.storage_busy")?;
    tx.execute("DELETE FROM replays WHERE mutation_id IN (SELECT mutation_id FROM replays WHERE expires_ms <= ?1 LIMIT 16)", [sql_number(now)?]).map_err(db_error)?;
    if let Some(result) = mutation_replay(&tx, mutation_id, &fingerprint, None)? {
        return Ok((result, Some(IdempotencyResultOrigin::Reused)));
    }
    let replay_count: i64 = tx
        .query_row("SELECT count(*) FROM replays", [], |row| row.get(0))
        .map_err(db_error)?;
    if replay_count >= REPLAY_LIMIT {
        return Err("remote.idempotency_capacity_reached");
    }
    prune_transfers(&tx, now)?;
    let result = match request.action.as_str() {
        "pixel_room.beichen_position_command" => beichen_position::command(
            &tx,
            source,
            decode(&request.arguments)?,
            now,
            expected_position_revision,
            native_roster,
        ),
        "pixel_room.world_write_part" => {
            write_world_part(&tx, source, decode(&request.arguments)?, now)
        }
        "pixel_room.world_upload_abort" => {
            abort_transfer(&tx, "world_uploads", decode(&request.arguments)?)
        }
        "pixel_room.image_upload_begin" => begin_image(&tx, decode(&request.arguments)?, now),
        "pixel_room.image_upload_part" => write_image_part(&tx, decode(&request.arguments)?, now),
        "pixel_room.image_upload_finish" => finish_image(&tx, decode(&request.arguments)?, now),
        "pixel_room.image_upload_abort" => {
            abort_transfer(&tx, "image_uploads", decode(&request.arguments)?)
        }
        _ => Err("pixel_room.operation_unsupported"),
    };
    let result = match result {
        Ok(result) => result,
        Err("pixel_room.asset_quota_exceeded")
            if request.action == "pixel_room.image_upload_begin" =>
        {
            tx.commit().map_err(db_error)?;
            return Err("pixel_room.asset_quota_exceeded");
        }
        Err(error) => return Err(error),
    };
    tx.execute(
        "INSERT INTO replays(mutation_id,fingerprint,result_json,expires_ms) VALUES(?1,?2,?3,?4)",
        params![
            mutation_id,
            fingerprint,
            serde_json::to_string(&result).map_err(|_| "pixel_room.invalid_payload")?,
            sql_number(now.saturating_add(REPLAY_TTL_MS))?
        ],
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    Ok((result, Some(IdempotencyResultOrigin::Executed)))
}

fn mutation_identity(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<(&str, String), &'static str> {
    let mutation_id = request
        .arguments
        .get("mutation_id")
        .and_then(Value::as_str)
        .ok_or("remote.idempotency_required")?;
    lower_hex(mutation_id, 32)?;
    if request.idempotency_key.as_deref() != Some(mutation_id) {
        return Err("remote.idempotency_conflict");
    }
    let encoded_arguments =
        serde_json::to_vec(&request.arguments).map_err(|_| "pixel_room.invalid_payload")?;
    let mut hash = Sha256::new();
    hash.update(request.action.as_bytes());
    hash.update(&encoded_arguments);
    Ok((mutation_id, format!("{:x}", hash.finalize())))
}

fn mutation_replay(
    connection: &Connection,
    mutation_id: &str,
    fingerprint: &str,
    unexpired_at: Option<u64>,
) -> Result<Option<Value>, &'static str> {
    let stored: Option<(String, String, u64)> = connection
        .query_row(
            "SELECT fingerprint,result_json,expires_ms FROM replays WHERE mutation_id=?1",
            [mutation_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((stored_fingerprint, result, expires)) = stored else {
        return Ok(None);
    };
    if unexpired_at.is_some_and(|now| expires <= now) {
        return Ok(None);
    }
    if stored_fingerprint != fingerprint {
        return Err("remote.idempotency_conflict");
    }
    serde_json::from_str(&result)
        .map(Some)
        .map_err(|_| "pixel_room.storage_corrupt")
}

fn open_store(directory: &Path) -> Result<Connection, &'static str> {
    if let Ok(metadata) = fs::symlink_metadata(directory) {
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) || !metadata.is_dir() {
            return Err("pixel_room.storage_invalid");
        }
    }
    fs::create_dir_all(directory).map_err(|_| "pixel_room.storage_unavailable")?;
    let path = directory.join("room.sqlite3");
    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) || !metadata.is_file() {
            return Err("pixel_room.storage_invalid");
        }
    }
    let mut connection = Connection::open(path).map_err(|_| "pixel_room.storage_unavailable")?;
    connection
        .busy_timeout(Duration::from_millis(500))
        .map_err(db_error)?;
    connection
        .execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(db_error)?;
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_error)?;
    match version {
        0 => {
            connection
                .execute_batch(&format!("BEGIN IMMEDIATE;{SCHEMA}COMMIT;"))
                .map_err(db_error)?;
        }
        1 => {
            upgrade_retired_store(&mut connection)?;
            ai_avatar::upgrade_selection_store(&connection)?;
            beichen_position::upgrade_store(&connection)?;
        }
        2 => {
            ai_avatar::upgrade_selection_store(&connection)?;
            beichen_position::upgrade_store(&connection)?;
        }
        3 => beichen_position::upgrade_store(&connection)?,
        4 | 5 | 6 => {}
        _ => return Err("pixel_room.future_version"),
    }
    shared::upgrade(&connection)?;
    personal_sources::upgrade(&connection)?;
    Ok(connection)
}
fn upgrade_retired_store(connection: &mut Connection) -> Result<(), &'static str> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let records = {
        let mut statement = tx
            .prepare("SELECT channel,world_json FROM documents")
            .map_err(db_error)?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?
    };
    let mut retired = Vec::new();
    let mut live_assets = BTreeSet::new();
    for (channel, encoded) in records {
        let world: Value =
            serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?;
        match world["schemaVersion"].as_u64() {
            Some(1 | 2) => retired.push(channel),
            Some(3) => live_assets.extend(
                collect_pixel_room_world_asset_refs(&world)
                    .map_err(|_| "pixel_room.storage_corrupt")?,
            ),
            Some(version) if version > 3 => return Err("pixel_room.future_version"),
            _ => return Err("pixel_room.storage_corrupt"),
        }
    }
    // This database belongs only to the pixel room. Keep every formal document and its assets.
    for channel in retired {
        tx.execute("DELETE FROM documents WHERE channel=?1", [channel])
            .map_err(db_error)?;
    }
    let assets = {
        let mut statement = tx
            .prepare("SELECT asset_id FROM assets")
            .map_err(db_error)?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)?
    };
    for asset in assets {
        if !live_assets.contains(&asset) {
            tx.execute("DELETE FROM assets WHERE asset_id=?1", [asset])
                .map_err(db_error)?;
        }
    }
    tx.execute_batch(
        "DELETE FROM world_uploads; DELETE FROM image_uploads; DELETE FROM replays;
        DROP TABLE migration_documents; DROP TABLE migration;
        ALTER TABLE world_uploads DROP COLUMN migration_id;
        PRAGMA user_version=2;",
    )
    .map_err(db_error)?;
    tx.commit().map_err(db_error)
}

fn require_current_world(world: &Value) -> Result<(), &'static str> {
    match world["schemaVersion"].as_u64() {
        Some(3) => Ok(()),
        Some(version) if version > 3 => Err("pixel_room.future_version"),
        _ => Err("pixel_room.world_invalid"),
    }
}

fn source_info(connection: &Connection, source: &Source) -> Result<Value, &'static str> {
    let has_world: bool = connection
        .query_row("SELECT EXISTS(SELECT 1 FROM documents)", [], |row| {
            row.get(0)
        })
        .map_err(db_error)?;
    let mut statement = connection
        .prepare("SELECT world_json FROM documents")
        .map_err(db_error)?;
    let worlds = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    for world in worlds {
        let world: Value = serde_json::from_str(&world.map_err(db_error)?)
            .map_err(|_| "pixel_room.storage_corrupt")?;
        require_current_world(&world)?;
    }
    Ok(
        json!({"source_owner_id":source.owner_id,"source_owner_display_name":source.owner_name,"workspace_id":source.workspace_id,"has_world":has_world}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadWorld {
    channel: String,
    byte_offset: usize,
    max_bytes: usize,
    expected_revision: Option<u64>,
    expected_source_revision: Option<u64>,
}
fn read_world(
    connection: &Connection,
    source: &Source,
    request: ReadWorld,
) -> Result<Value, &'static str> {
    channel(&request.channel)?;
    if request.max_bytes == 0
        || request.max_bytes > WORLD_FRAGMENT_BYTES
        || request.byte_offset > WORLD_MAX_BYTES
    {
        return Err("pixel_room.invalid_payload");
    }
    let row = connection.query_row("SELECT channel,revision,length(CAST(world_json AS BLOB)),substr(CAST(world_json AS BLOB),?2,?3),json_extract(world_json,'$.schemaVersion') FROM documents WHERE channel=?1 OR (?1='draft' AND channel='published') ORDER BY CASE WHEN channel=?1 THEN 0 ELSE 1 END LIMIT 1", params![request.channel, request.byte_offset as i64 + 1, request.max_bytes as i64], |row| Ok((row.get::<_,String>(0)?, row.get::<_,u64>(1)?, row.get::<_,usize>(2)?, row.get::<_,Vec<u8>>(3)?,row.get::<_,u64>(4)?))).optional().map_err(db_error)?;
    let (source_channel, source_revision, total_bytes, bytes) = match row {
        Some((channel, revision, total, bytes, version)) => {
            if version > 3 {
                return Err("pixel_room.future_version");
            }
            if version != 3 {
                return Err("pixel_room.world_invalid");
            }
            (channel, revision, total, bytes)
        }
        None => {
            let encoded = serde_json::to_vec(&default_world(source)?)
                .map_err(|_| "pixel_room.invalid_payload")?;
            let end = request
                .byte_offset
                .saturating_add(request.max_bytes)
                .min(encoded.len());
            let fragment = if request.byte_offset < encoded.len() {
                encoded[request.byte_offset..end].to_vec()
            } else {
                Vec::new()
            };
            (request.channel.clone(), 0, encoded.len(), fragment)
        }
    };
    let revision = if source_channel == request.channel {
        source_revision
    } else {
        0
    };
    if request
        .expected_revision
        .is_some_and(|expected| expected != revision)
        || request
            .expected_source_revision
            .is_some_and(|expected| expected != source_revision)
    {
        return Err("pixel_room.revision_conflict");
    }
    if request.byte_offset >= total_bytes {
        return Err("pixel_room.invalid_payload");
    }
    let fragment = utf8_fragment(&bytes)?;
    if fragment.is_empty() {
        return Err("pixel_room.invalid_payload");
    }
    let end = request.byte_offset + fragment.len();
    Ok(
        json!({"range":{"revision":revision,"source_revision":source_revision,"source_channel":source_channel,"fragment":fragment,"next_byte_offset":if end < total_bytes { Some(end) } else { None },"total_byte_length":total_bytes,"source_owner_id":source.owner_id,"workspace_id":source.workspace_id}}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldPart {
    mutation_id: String,
    upload_id: String,
    mode: String,
    expected_revision: u64,
    #[serde(default)]
    expected_source_revision: Option<u64>,
    part_index: u16,
    part_count: u16,
    total_byte_length: usize,
    fragment: String,
}
fn write_world_part(
    tx: &Transaction<'_>,
    source: &Source,
    request: WorldPart,
    now: u64,
) -> Result<Value, &'static str> {
    lower_hex(&request.mutation_id, 32)?;
    lower_hex(&request.upload_id, 32)?;
    if !matches!(request.mode.as_str(), "draft" | "publish" | "shared")
        || request.part_count == 0
        || request.part_count > 128
        || request.part_index >= request.part_count
        || request.total_byte_length == 0
        || request.total_byte_length > WORLD_MAX_BYTES
        || request.fragment.is_empty()
        || request.fragment.len() > WORLD_FRAGMENT_BYTES
    {
        return Err("pixel_room.invalid_payload");
    }
    if request.part_index == 0 {
        let open: i64 = tx
            .query_row("SELECT count(*) FROM world_uploads", [], |row| row.get(0))
            .map_err(db_error)?;
        if open >= 2 {
            return Err("pixel_room.upload_capacity_reached");
        }
        tx.execute("INSERT INTO world_uploads(upload_id,mode,expected_revision,part_count,total_bytes,expires_ms,expected_source_revision) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![request.upload_id,request.mode,sql_number(request.expected_revision)?,request.part_count,request.total_byte_length as i64,sql_number(now.saturating_add(TRANSFER_TTL_MS))?,request.expected_source_revision.map(sql_number).transpose()?]).map_err(db_error)?;
    }
    let upload = tx.query_row("SELECT mode,expected_revision,part_count,total_bytes,received_parts,received_bytes,expires_ms,actor_kind,expected_source_revision FROM world_uploads WHERE upload_id=?1", [&request.upload_id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,u64>(1)?,row.get::<_,u16>(2)?,row.get::<_,usize>(3)?,row.get::<_,u16>(4)?,row.get::<_,usize>(5)?,row.get::<_,u64>(6)?,row.get::<_,String>(7)?,row.get::<_,Option<u64>>(8)?))).optional().map_err(db_error)?.ok_or("pixel_room.upload_expired")?;
    if upload.0 != request.mode
        || upload.1 != request.expected_revision
        || upload.2 != request.part_count
        || upload.3 != request.total_byte_length
        || upload.4 != request.part_index
        || upload.6 <= now
        || upload.7 != "native"
        || upload.8 != request.expected_source_revision
    {
        return Err("pixel_room.upload_offset_conflict");
    }
    let received_bytes = upload.5 + request.fragment.len();
    if received_bytes > request.total_byte_length {
        return Err("pixel_room.invalid_payload");
    }
    tx.execute(
        "INSERT INTO world_parts(upload_id,part_index,fragment) VALUES(?1,?2,?3)",
        params![request.upload_id, request.part_index, request.fragment],
    )
    .map_err(db_error)?;
    let complete = request.part_index + 1 == request.part_count;
    let mut revision = request.expected_revision;
    let mut changed = false;
    if complete {
        if received_bytes != request.total_byte_length {
            return Err("pixel_room.invalid_payload");
        }
        let mut statement = tx
            .prepare("SELECT fragment FROM world_parts WHERE upload_id=?1 ORDER BY part_index")
            .map_err(db_error)?;
        let parts = statement
            .query_map([&request.upload_id], |row| row.get::<_, String>(0))
            .map_err(db_error)?;
        let mut encoded = String::with_capacity(request.total_byte_length);
        for part in parts {
            encoded.push_str(&part.map_err(db_error)?);
        }
        let mut world: Value =
            serde_json::from_str(&encoded).map_err(|_| "pixel_room.world_invalid")?;
        validate_pixel_room_world_document(&world, request.mode == "publish")
            .map_err(|_| "pixel_room.world_invalid")?;
        let (published, _) = load_world(tx, source, "published")?;
        shared::require_native_candidate(source, &world, &published)?;
        let target = if request.mode == "draft" {
            "draft"
        } else {
            "published"
        };
        let (current, current_revision) = load_world(tx, source, target)?;
        if request.expected_revision != current_revision {
            return Err("pixel_room.revision_conflict");
        }
        if request.mode == "publish" {
            let candidate = world.clone();
            let base = shared::load_base(tx)?;
            world = shared::merge_publication(source, &current, &world, base.as_ref())?;
            shared::save_base(tx, &candidate)?;
        }
        if request.mode == "draft" {
            shared::capture_draft_base(tx, source, request.expected_source_revision)?;
        }
        if request.mode == "shared" {
            validate_pixel_room_shared_world_structure(&current, &world)
                .map_err(|_| "pixel_room.structure_forbidden")?;
        }
        world["revision"] = json!(current_revision);
        if world != current {
            revision = current_revision
                .checked_add(1)
                .ok_or("pixel_room.storage_corrupt")?;
            world["revision"] = json!(revision);
            validate_assets(tx, &world)?;
            persist_world(tx, target, &world, revision)?;
            changed = true;
            gc_assets(tx, now)?;
        }
        tx.execute(
            "DELETE FROM world_uploads WHERE upload_id=?1",
            [&request.upload_id],
        )
        .map_err(db_error)?;
    } else {
        tx.execute(
            "UPDATE world_uploads SET received_parts=?2,received_bytes=?3 WHERE upload_id=?1",
            params![
                request.upload_id,
                request.part_index + 1,
                received_bytes as i64
            ],
        )
        .map_err(db_error)?;
    }
    Ok(
        json!({"progress":{"upload_id":request.upload_id,"received_parts":request.part_index+1,"committed":complete,"changed":changed,"revision":revision}}),
    )
}

fn load_world(
    connection: &Connection,
    source: &Source,
    target: &str,
) -> Result<(Value, u64), &'static str> {
    let record = connection.query_row("SELECT channel,revision,world_json FROM documents WHERE channel=?1 OR (?1='draft' AND channel='published') ORDER BY CASE WHEN channel=?1 THEN 0 ELSE 1 END LIMIT 1", [target], |row| Ok((row.get::<_,String>(0)?,row.get::<_,u64>(1)?,row.get::<_,String>(2)?))).optional().map_err(db_error)?;
    match record {
        Some((stored_channel, revision, encoded)) => {
            let mut world: Value =
                serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?;
            require_current_world(&world)?;
            let revision = if stored_channel == target {
                revision
            } else {
                0
            };
            world["revision"] = json!(revision);
            Ok((world, revision))
        }
        None => Ok((default_world(source)?, 0)),
    }
}
fn default_world(source: &Source) -> Result<Value, &'static str> {
    static PARSED: OnceLock<Value> = OnceLock::new();
    let mut world = PARSED
        .get_or_init(|| serde_json::from_str(TEMPLATE).expect("checked room preset"))
        .clone();
    world["ownerId"] = json!(source.owner_id);
    for map in world["maps"]
        .as_array_mut()
        .ok_or("pixel_room.storage_corrupt")?
    {
        map["ownership"] = json!({"kind":"personal","ownerId":source.owner_id});
    }
    for avatar in world["avatars"]
        .as_array_mut()
        .ok_or("pixel_room.storage_corrupt")?
    {
        avatar["ownerId"] = json!(source.owner_id);
        if avatar["id"] == "owner" {
            avatar["name"] = json!(source.owner_name);
        }
    }
    if let Some(characters) = world.get_mut("characterDefinitions") {
        for character in characters
            .as_array_mut()
            .ok_or("pixel_room.storage_corrupt")?
        {
            character["ownerId"] = json!(source.owner_id);
        }
    }
    require_source_owner(source, &world)?;
    Ok(world)
}
fn require_source_owner(source: &Source, world: &Value) -> Result<(), &'static str> {
    if world["ownerId"] != source.owner_id
        || world["maps"]
            .as_array()
            .ok_or("pixel_room.world_invalid")?
            .iter()
            .any(|map| {
                map["ownership"]["kind"] == "personal"
                    && map["ownership"]["ownerId"] != source.owner_id
            })
        || world["avatars"]
            .as_array()
            .ok_or("pixel_room.world_invalid")?
            .iter()
            .any(|avatar| avatar["ownerId"] != source.owner_id)
        || world.get("characterDefinitions").is_some_and(|characters| {
            characters.as_array().is_none_or(|characters| {
                characters
                    .iter()
                    .any(|character| character["ownerId"] != source.owner_id)
            })
        })
    {
        return Err("pixel_room.owner_mismatch");
    }
    Ok(())
}
fn persist_world(
    tx: &Transaction<'_>,
    target: &str,
    world: &Value,
    revision: u64,
) -> Result<(), &'static str> {
    let encoded = serde_json::to_string(world).map_err(|_| "pixel_room.world_invalid")?;
    if encoded.len() > WORLD_MAX_BYTES {
        return Err("pixel_room.world_too_large");
    }
    tx.execute("INSERT INTO documents(channel,revision,world_json) VALUES(?1,?2,?3) ON CONFLICT(channel) DO UPDATE SET revision=excluded.revision,world_json=excluded.world_json", params![target,sql_number(revision)?,encoded]).map_err(db_error)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BeginImage {
    mutation_id: String,
    mime_type: String,
    display_name: String,
    total_byte_length: usize,
    sha256: String,
}
fn begin_image(tx: &Transaction<'_>, request: BeginImage, now: u64) -> Result<Value, &'static str> {
    lower_hex(&request.mutation_id, 32)?;
    lower_hex(&request.sha256, 64)?;
    image_mime(&request.mime_type)?;
    visible(&request.display_name, 128)?;
    if request.total_byte_length == 0 || request.total_byte_length > IMAGE_MAX_BYTES {
        return Err("pixel_room.asset_too_large");
    }
    gc_assets(tx, now)?;
    let open: i64 = tx
        .query_row("SELECT count(*) FROM image_uploads", [], |row| row.get(0))
        .map_err(db_error)?;
    let total: i64 = tx.query_row("SELECT (SELECT coalesce(sum(total_bytes),0) FROM assets)+(SELECT coalesce(sum(total_bytes),0) FROM image_uploads)", [], |row| row.get(0)).map_err(db_error)?;
    if open >= 8 || total + request.total_byte_length as i64 > IMAGE_QUOTA_BYTES {
        return Err("pixel_room.asset_quota_exceeded");
    }
    let upload_id = ipc::random_hex(16)?;
    let asset_id = ipc::random_hex(16)?;
    tx.execute("INSERT INTO image_uploads(upload_id,asset_id,mime_type,display_name,total_bytes,sha256,created_ms,expires_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)", params![upload_id,asset_id,request.mime_type,request.display_name,request.total_byte_length as i64,request.sha256,sql_number(now)?,sql_number(now.saturating_add(TRANSFER_TTL_MS))?]).map_err(db_error)?;
    Ok(json!({"upload_id":upload_id,"asset_id":asset_id}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImagePart {
    mutation_id: String,
    upload_id: String,
    part_index: u32,
    bytes_base64: String,
}
fn write_image_part(
    tx: &Transaction<'_>,
    request: ImagePart,
    now: u64,
) -> Result<Value, &'static str> {
    lower_hex(&request.mutation_id, 32)?;
    lower_hex(&request.upload_id, 32)?;
    if request.bytes_base64.len() > IMAGE_FRAGMENT_BYTES.div_ceil(3) * 4
        || request.part_index >= 1024
    {
        return Err("pixel_room.invalid_payload");
    }
    let bytes = Base64UrlUnpadded::decode_vec(&request.bytes_base64)
        .map_err(|_| "pixel_room.invalid_payload")?;
    if bytes.is_empty() || bytes.len() > IMAGE_FRAGMENT_BYTES {
        return Err("pixel_room.invalid_payload");
    }
    let (received_parts,received_bytes,total,expires): (u32,usize,usize,u64) = tx.query_row("SELECT received_parts,received_bytes,total_bytes,expires_ms FROM image_uploads WHERE upload_id=?1", [&request.upload_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional().map_err(db_error)?.ok_or("pixel_room.upload_expired")?;
    if received_parts != request.part_index
        || received_bytes + bytes.len() > total
        || expires <= now
    {
        return Err("pixel_room.upload_offset_conflict");
    }
    tx.execute(
        "INSERT INTO image_parts(upload_id,part_index,bytes) VALUES(?1,?2,?3)",
        params![request.upload_id, request.part_index, bytes],
    )
    .map_err(db_error)?;
    tx.execute(
        "UPDATE image_uploads SET received_parts=?2,received_bytes=?3 WHERE upload_id=?1",
        params![
            request.upload_id,
            request.part_index + 1,
            (received_bytes + bytes.len()) as i64
        ],
    )
    .map_err(db_error)?;
    Ok(json!({"received_parts":request.part_index+1}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadMutation {
    mutation_id: String,
    upload_id: String,
}
fn finish_image(
    tx: &Transaction<'_>,
    request: UploadMutation,
    now: u64,
) -> Result<Value, &'static str> {
    lower_hex(&request.mutation_id, 32)?;
    lower_hex(&request.upload_id, 32)?;
    let row = tx.query_row("SELECT asset_id,mime_type,display_name,total_bytes,received_bytes,sha256,created_ms,expires_ms FROM image_uploads WHERE upload_id=?1", [&request.upload_id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,usize>(3)?,row.get::<_,usize>(4)?,row.get::<_,String>(5)?,row.get::<_,u64>(6)?,row.get::<_,u64>(7)?))).optional().map_err(db_error)?.ok_or("pixel_room.upload_expired")?;
    if row.3 != row.4 || row.7 <= now {
        return Err("pixel_room.upload_offset_conflict");
    }
    let mut statement = tx
        .prepare("SELECT bytes FROM image_parts WHERE upload_id=?1 ORDER BY part_index")
        .map_err(db_error)?;
    let parts = statement
        .query_map([&request.upload_id], |row| row.get::<_, Vec<u8>>(0))
        .map_err(db_error)?;
    let mut bytes = Vec::with_capacity(row.3);
    for part in parts {
        bytes.extend_from_slice(&part.map_err(db_error)?);
    }
    if bytes.len() != row.3 || format!("{:x}", Sha256::digest(&bytes)) != row.5 {
        return Err("pixel_room.asset_integrity_mismatch");
    }
    tx.execute("INSERT INTO assets(asset_id,mime_type,display_name,total_bytes,created_ms,bytes,lease_expires_ms) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![row.0,row.1,row.2,row.3 as i64,sql_number(row.6)?,bytes,sql_number(now.saturating_add(TRANSFER_TTL_MS))?]).map_err(db_error)?;
    tx.execute(
        "DELETE FROM image_uploads WHERE upload_id=?1",
        [&request.upload_id],
    )
    .map_err(db_error)?;
    Ok(json!({"asset":asset_metadata(&row.0,&row.1,&row.2,row.3,row.6)}))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadImage {
    asset_id: String,
    byte_offset: usize,
    max_bytes: usize,
}
fn read_image(connection: &Connection, request: ReadImage) -> Result<Value, &'static str> {
    lower_hex(&request.asset_id, 32)?;
    if request.max_bytes == 0
        || request.max_bytes > IMAGE_FRAGMENT_BYTES
        || request.byte_offset > IMAGE_MAX_BYTES
    {
        return Err("pixel_room.invalid_payload");
    }
    let row = connection.query_row("SELECT mime_type,display_name,total_bytes,created_ms,substr(bytes,?2,?3) FROM assets WHERE asset_id=?1", params![request.asset_id,request.byte_offset as i64+1,request.max_bytes as i64], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,usize>(2)?,row.get::<_,u64>(3)?,row.get::<_,Vec<u8>>(4)?))).optional().map_err(db_error)?.ok_or("pixel_room.asset_not_found")?;
    if request.byte_offset >= row.2 {
        return Err("pixel_room.invalid_payload");
    }
    let end = request.byte_offset + row.4.len();
    Ok(
        json!({"asset":asset_metadata(&request.asset_id,&row.0,&row.1,row.2,row.3),"bytes_base64":Base64UrlUnpadded::encode_string(&row.4),"next_byte_offset":if end < row.2 { Some(end) } else { None }}),
    )
}
fn asset_metadata(id: &str, mime: &str, name: &str, bytes: usize, created: u64) -> Value {
    json!({"assetRef":id,"kind":"image","mimeType":mime,"displayName":name,"sizeBytes":bytes,"createdAtUnixMs":created})
}
fn abort_transfer(
    tx: &Transaction<'_>,
    table: &str,
    request: UploadMutation,
) -> Result<Value, &'static str> {
    lower_hex(&request.mutation_id, 32)?;
    lower_hex(&request.upload_id, 32)?;
    let query = match table {
        "world_uploads" => "DELETE FROM world_uploads WHERE upload_id=?1",
        "image_uploads" => "DELETE FROM image_uploads WHERE upload_id=?1",
        _ => return Err("pixel_room.invalid_payload"),
    };
    let removed = tx.execute(query, [&request.upload_id]).map_err(db_error)? > 0;
    Ok(json!({"removed":removed}))
}

fn validate_assets(connection: &Connection, world: &Value) -> Result<(), &'static str> {
    for id in collect_pixel_room_world_asset_refs(world).map_err(|_| "pixel_room.world_invalid")? {
        if ai_avatar::is_default_asset(&id)? {
            continue;
        }
        let exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM assets WHERE asset_id=?1)",
                [&id],
                |row| row.get(0),
            )
            .map_err(db_error)?;
        if !exists {
            return Err("pixel_room.asset_not_found");
        }
    }
    Ok(())
}
fn gc_assets(tx: &Transaction<'_>, now: u64) -> Result<(), &'static str> {
    let mut live = BTreeSet::new();
    let mut statement = tx
        .prepare("SELECT world_json FROM documents")
        .map_err(db_error)?;
    let documents = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    for document in documents {
        let document: Value = serde_json::from_str(&document.map_err(db_error)?)
            .map_err(|_| "pixel_room.storage_corrupt")?;
        require_current_world(&document)?;
        live.extend(
            collect_pixel_room_world_asset_refs(&document)
                .map_err(|_| "pixel_room.storage_corrupt")?,
        );
    }
    live.extend(ai_avatar::selected_asset_refs(tx)?);
    let mut statement = tx
        .prepare("SELECT asset_id,lease_expires_ms FROM assets ORDER BY total_bytes DESC")
        .map_err(db_error)?;
    let assets = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<u64>>(1)?))
        })
        .map_err(db_error)?;
    let mut removed = 0;
    for asset in assets {
        let (id, lease) = asset.map_err(db_error)?;
        if live.contains(&id) {
            tx.execute("UPDATE assets SET lease_expires_ms=NULL WHERE asset_id=?1 AND lease_expires_ms IS NOT NULL", [&id]).map_err(db_error)?;
        } else if lease.is_none() {
            tx.execute("UPDATE assets SET lease_expires_ms=?2 WHERE asset_id=?1 AND lease_expires_ms IS NULL", params![id, sql_number(now.saturating_add(UNREFERENCED_ASSET_GRACE_MS))?]).map_err(db_error)?;
        } else if lease.is_some_and(|expires| expires <= now) && removed < 256 {
            tx.execute("DELETE FROM assets WHERE asset_id=?1", [&id])
                .map_err(db_error)?;
            removed += 1;
        }
    }
    Ok(())
}
fn prune_transfers(tx: &Transaction<'_>, now: u64) -> Result<(), &'static str> {
    for table in ["world_uploads", "image_uploads"] {
        let query = if table == "world_uploads" {
            "DELETE FROM world_uploads WHERE upload_id IN (SELECT upload_id FROM world_uploads WHERE expires_ms<=?1 LIMIT 8)"
        } else {
            "DELETE FROM image_uploads WHERE upload_id IN (SELECT upload_id FROM image_uploads WHERE expires_ms<=?1 LIMIT 8)"
        };
        tx.execute(query, [sql_number(now)?]).map_err(db_error)?;
    }
    Ok(())
}

fn activity_projection(beichen: &DesktopBeichenState, now: u64) -> Result<Value, &'static str> {
    let Some(process) = beichen.process_presence_snapshot()? else {
        return Ok(Value::Null);
    };
    let (state, text) = match process.phase {
        ProcessPhase::Running if process.conversation_active => ("working", "工作中"),
        ProcessPhase::Running => match process.health {
            ProcessHealth::Unhealthy => ("failed", "暂不可用"),
            ProcessHealth::Degraded => ("active", "需要关注"),
            ProcessHealth::Pending => ("active", "启动中"),
            ProcessHealth::NotApplicable | ProcessHealth::Healthy => ("idle", "待命"),
        },
        ProcessPhase::Starting => ("active", "启动中"),
        ProcessPhase::Stopping => ("away", "停止中"),
        ProcessPhase::RestartBackoff => ("active", "重启中"),
        ProcessPhase::RestartExhausted => ("failed", "暂不可用"),
        ProcessPhase::Stopped => ("away", "休息中"),
    };
    Ok(json!({"updatedAtUnixMs":now,"user":null,"beichen":{"state":state,"statusText":text}}))
}
fn decode<T: serde::de::DeserializeOwned>(arguments: &Value) -> Result<T, &'static str> {
    serde_json::from_value(arguments.clone()).map_err(|_| "pixel_room.invalid_payload")
}
fn empty_arguments(arguments: &Value) -> Result<(), &'static str> {
    if arguments.as_object().is_some_and(serde_json::Map::is_empty) {
        Ok(())
    } else {
        Err("pixel_room.invalid_payload")
    }
}
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x0400 != 0
}
#[cfg(not(windows))]
const fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}
fn channel(value: &str) -> Result<(), &'static str> {
    if matches!(value, "draft" | "published") {
        Ok(())
    } else {
        Err("pixel_room.invalid_payload")
    }
}
fn lower_hex(value: &str, size: usize) -> Result<(), &'static str> {
    if value.len() == size
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err("pixel_room.invalid_payload")
    }
}
fn visible(value: &str, max: usize) -> Result<(), &'static str> {
    if !value.trim().is_empty()
        && value.chars().count() <= max
        && !value.chars().any(char::is_control)
    {
        Ok(())
    } else {
        Err("pixel_room.invalid_payload")
    }
}
fn image_mime(value: &str) -> Result<(), &'static str> {
    if matches!(
        value,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        Ok(())
    } else {
        Err("pixel_room.unsupported_asset_type")
    }
}
fn sql_number(value: u64) -> Result<i64, &'static str> {
    i64::try_from(value).map_err(|_| "pixel_room.invalid_payload")
}
fn utf8_fragment(bytes: &[u8]) -> Result<&str, &'static str> {
    match std::str::from_utf8(bytes) {
        Ok(value) => Ok(value),
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .map_err(|_| "pixel_room.invalid_payload")
        }
        Err(_) => Err("pixel_room.invalid_payload"),
    }
}
fn db_error(_: rusqlite::Error) -> &'static str {
    "pixel_room.storage_failed"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use yichen_identity::{IdentityProfileService, PersonId};
    use yichen_runtime::DataRootLayout;

    const NOW: u64 = 1_900_000_000_000;
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn retired_store(fixture: &Fixture) -> Connection {
        let connection =
            Connection::open(fixture.0.directory.join("room.sqlite3")).expect("old pixel store");
        connection.execute_batch(SCHEMA).expect("base schema");
        connection.execute_batch("DROP TABLE ai_avatar_selection;
            DROP TABLE beichen_placement;
            ALTER TABLE world_uploads ADD COLUMN migration_id TEXT;
            CREATE TABLE migration (id INTEGER PRIMARY KEY, migration_id TEXT NOT NULL, complete INTEGER NOT NULL);
            CREATE TABLE migration_documents (channel TEXT PRIMARY KEY, migration_id TEXT NOT NULL, world_json TEXT NOT NULL);
            CREATE TABLE unrelated_fixture (value TEXT NOT NULL);
            INSERT INTO unrelated_fixture VALUES('untouched');
            PRAGMA user_version=1;").expect("retired import schema");
        connection
    }

    #[test]
    fn retired_storage_rebuilds_only_old_worlds_and_preserves_formal_assets() {
        let fixture = Fixture::new();
        let connection = retired_store(&fixture);
        let mut retired = default_world(&fixture.0).expect("preset");
        retired["schemaVersion"] = json!(2);
        retired["name"] = json!("Retired test room");
        let mut formal = default_world(&fixture.0).expect("formal preset");
        formal["name"] = json!("Formal draft");
        formal["revision"] = json!(7);
        let live = "1".repeat(32);
        let old = "2".repeat(32);
        formal["avatars"][0]["image"] = asset_image(&live);
        for id in [&live, &old] {
            connection
                .execute(
                    "INSERT INTO assets VALUES(?1,'image/png','image.png',1,?2,x'00',NULL)",
                    params![id, NOW],
                )
                .expect("asset");
        }
        connection
            .execute(
                "INSERT INTO documents VALUES('published',4,?1)",
                [retired.to_string()],
            )
            .expect("old world");
        connection
            .execute(
                "INSERT INTO documents VALUES('draft',7,?1)",
                [formal.to_string()],
            )
            .expect("formal world");
        connection
            .execute_batch(
                "INSERT INTO migration VALUES(1,'old-import',0);
            INSERT INTO migration_documents VALUES('draft','old-import','{}');
            INSERT INTO replays VALUES('old-replay','old-fingerprint','{}',1);",
            )
            .expect("retired staging");
        drop(connection);
        let upgraded = open_store(&fixture.0.directory).expect("upgrade");
        assert_eq!(
            upgraded
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .expect("version"),
            5
        );
        assert_eq!(
            upgraded
                .query_row("SELECT count(*) FROM documents", [], |row| row
                    .get::<_, i64>(0))
                .expect("formal only"),
            1
        );
        assert_eq!(
            load_world(&upgraded, &fixture.0, "draft")
                .expect("formal retained")
                .0,
            formal
        );
        assert_eq!(
            load_world(&upgraded, &fixture.0, "published")
                .expect("new default")
                .0["schemaVersion"],
            3
        );
        assert_eq!(
            upgraded
                .query_row("SELECT asset_id FROM assets", [], |row| row
                    .get::<_, String>(0))
                .expect("formal image retained"),
            live
        );
        assert_eq!(
            upgraded
                .query_row("SELECT count(*) FROM replays", [], |row| row
                    .get::<_, i64>(0))
                .expect("old replay cleared"),
            0
        );
        assert_eq!(upgraded.query_row("SELECT count(*) FROM sqlite_master WHERE name IN ('migration','migration_documents')", [], |row| row.get::<_, i64>(0)).expect("old staging removed"), 0);
        assert_eq!(
            upgraded
                .query_row("SELECT value FROM unrelated_fixture", [], |row| row
                    .get::<_, String>(0))
                .expect("unrelated untouched"),
            "untouched"
        );
        drop(upgraded);
        assert_eq!(fixture.read("draft").0, formal);
        assert!(!is_room_action(
            "system.pixel_room",
            "pixel_room.migration_begin"
        ));
        assert!(!is_room_action(
            "system.pixel_room",
            "pixel_room.migration_commit"
        ));
    }

    #[test]
    fn future_storage_is_refused_without_deleting_or_downgrading_it() {
        let fixture = Fixture::new();
        let connection = retired_store(&fixture);
        let mut future = default_world(&fixture.0).expect("preset");
        future["schemaVersion"] = json!(4);
        connection
            .execute(
                "INSERT INTO documents VALUES('published',9,?1)",
                [future.to_string()],
            )
            .expect("future world");
        connection.execute_batch("INSERT INTO migration VALUES(1,'retain-import',0);
            INSERT INTO assets VALUES('11111111111111111111111111111111','image/png','future.png',1,1,x'00',NULL);").expect("future assets");
        drop(connection);
        assert_eq!(
            open_store(&fixture.0.directory).expect_err("future is not retired"),
            "pixel_room.future_version"
        );
        let connection = Connection::open(fixture.0.directory.join("room.sqlite3"))
            .expect("inspect untouched fixture");
        assert_eq!(
            connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
                .expect("original version"),
            1
        );
        assert_eq!(
            connection
                .query_row("SELECT world_json FROM documents", [], |row| row
                    .get::<_, String>(0))
                .expect("future retained"),
            future.to_string()
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM assets", [], |row| row
                    .get::<_, i64>(0))
                .expect("asset retained"),
            1
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM migration", [], |row| row
                    .get::<_, i64>(0))
                .expect("transaction rolled back"),
            1
        );
        connection
            .execute_batch("PRAGMA user_version=7;")
            .expect("future database");
        drop(connection);
        assert_eq!(
            open_store(&fixture.0.directory).expect_err("future database refused"),
            "pixel_room.future_version"
        );
    }

    #[test]
    fn current_store_rejects_future_world_reads_and_source_discovery() {
        let fixture = Fixture::new();
        let connection = open_store(&fixture.0.directory).expect("formal store");
        let mut future = default_world(&fixture.0).expect("preset");
        future["schemaVersion"] = json!(4);
        connection
            .execute(
                "INSERT INTO documents VALUES('published',9,?1)",
                [future.to_string()],
            )
            .expect("future world");
        assert_eq!(
            fixture
                .invoke("pixel_room.source", json!({}))
                .expect_err("future source"),
            "pixel_room.future_version"
        );
        assert_eq!(fixture.invoke("pixel_room.world_read", json!({"channel":"published","byte_offset":0,"max_bytes":32768,"expected_revision":null,"expected_source_revision":null})).expect_err("future read"), "pixel_room.future_version");
        assert_eq!(
            connection
                .query_row("SELECT world_json FROM documents", [], |row| row
                    .get::<_, String>(0))
                .expect("future retained"),
            future.to_string()
        );
    }

    struct Fixture(Source);
    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "yichen-personal-room-test-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&directory).expect("owned test directory");
            Self(Source {
                owner_id: "a".repeat(64),
                owner_name: "Source A".to_owned(),
                workspace_id: "b".repeat(32),
                directory,
            })
        }
        fn request(
            &self,
            action: &str,
            mut arguments: Value,
        ) -> WorkspaceRemoteCapabilityInvokeRequest {
            let readonly = matches!(
                action,
                "pixel_room.source"
                    | "pixel_room.activity"
                    | "pixel_room.world_read"
                    | "pixel_room.image_read"
            );
            let mutation = if readonly {
                None
            } else {
                let id = format!("{:032x}", SEQUENCE.fetch_add(1, Ordering::Relaxed));
                arguments["mutation_id"] = json!(id);
                Some(id)
            };
            let request = WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: self.0.workspace_id.clone(),
                content_id: "system.pixel_room".to_owned(),
                action: action.to_owned(),
                effect: if readonly {
                    RemoteRequestEffect::ReadOnly
                } else {
                    RemoteRequestEffect::Mutation
                },
                idempotency_key: mutation,
                arguments,
            };
            request.validate().expect("bounded room request");
            request
        }
        fn invoke(&self, action: &str, arguments: Value) -> Result<Value, &'static str> {
            let request = self.request(action, arguments);
            invoke_source(&self.0, &request, Value::Null, NOW).map(|(result, _)| result)
        }
        fn save(&self, world: &Value, expected: u64, mode: &str) -> Result<Value, &'static str> {
            let encoded = serde_json::to_string(world).expect("encoded world");
            let fragments = fragments(&encoded);
            let upload = format!("{:032x}", SEQUENCE.fetch_add(1, Ordering::Relaxed));
            let mut progress = Value::Null;
            for (index, fragment) in fragments.iter().enumerate() {
                progress = self.invoke("pixel_room.world_write_part", json!({
                    "upload_id":upload,"mode":mode,"expected_revision":expected,
                    "part_index":index,"part_count":fragments.len(),"total_byte_length":encoded.len(),
                    "fragment":fragment,
                }))?;
            }
            Ok(progress["progress"].clone())
        }
        fn read(&self, channel: &str) -> (Value, Value) {
            let mut encoded = String::new();
            let mut offset = 0;
            let mut revision = None;
            let mut source_revision = None;
            loop {
                let response = self
                    .invoke(
                        "pixel_room.world_read",
                        json!({
                            "channel":channel,"byte_offset":offset,"max_bytes":32768,
                            "expected_revision":revision,"expected_source_revision":source_revision,
                        }),
                    )
                    .expect("read range");
                let range = response["range"].clone();
                revision = range["revision"].as_u64();
                source_revision = range["source_revision"].as_u64();
                encoded.push_str(range["fragment"].as_str().expect("UTF8 fragment"));
                if range["next_byte_offset"].is_null() {
                    return (
                        serde_json::from_str(&encoded).expect("complete world"),
                        range,
                    );
                }
                offset = range["next_byte_offset"].as_u64().expect("next offset") as usize;
            }
        }
        fn import_image(&self, bytes: &[u8]) -> String {
            let begin = self.invoke("pixel_room.image_upload_begin", json!({
                "mime_type":"image/png","display_name":"image.png","total_byte_length":bytes.len(),
                "sha256":format!("{:x}", Sha256::digest(bytes)),
            })).expect("begin image");
            let upload = begin["upload_id"].as_str().expect("upload id");
            for (index, fragment) in bytes.chunks(IMAGE_FRAGMENT_BYTES).enumerate() {
                self.invoke("pixel_room.image_upload_part", json!({"upload_id":upload,"part_index":index,"bytes_base64":Base64UrlUnpadded::encode_string(fragment)})).expect("image part");
            }
            let finish = self
                .invoke(
                    "pixel_room.image_upload_finish",
                    json!({"upload_id":upload}),
                )
                .expect("finish image");
            finish["asset"]["assetRef"]
                .as_str()
                .expect("asset ref")
                .to_owned()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let temporary = std::env::temp_dir();
            if self.0.directory.parent() == Some(temporary.as_path())
                && self.0.directory.file_name().is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with("yichen-personal-room-test-")
                })
            {
                let _ = fs::remove_dir_all(&self.0.directory);
            }
        }
    }
    fn fragments(encoded: &str) -> Vec<&str> {
        let mut fragments = Vec::new();
        let mut offset = 0;
        while offset < encoded.len() {
            let mut end = (offset + 24 * 1024).min(encoded.len());
            while !encoded.is_char_boundary(end) {
                end -= 1;
            }
            fragments.push(&encoded[offset..end]);
            offset = end;
        }
        fragments
    }
    fn asset_image(id: &str) -> Value {
        json!({"kind":"asset","assetRef":id,"width":24,"height":48})
    }

    #[test]
    fn source_is_the_verified_profile_owner_not_the_entry_device() {
        let fixture = Fixture::new();
        let data_root = DataRootLayout::initialize(
            &std::env::current_exe().expect("exe"),
            Some(&fixture.0.directory.join("data")),
        )
        .expect("data root");
        let identities = fixture.0.directory.join("identities");
        let workspaces = fixture.0.directory.join("workspaces");
        fs::create_dir(&identities).expect("identities");
        fs::create_dir(&workspaces).expect("workspaces");
        let profile = IdentityProfileService::new()
            .open_or_create(
                &identities,
                &workspaces,
                &PersonId::parse("a".repeat(64)).expect("person A"),
            )
            .expect("profile A");
        let beichen = DesktopBeichenState::new(data_root);
        let mut request = fixture.request("pixel_room.source", json!({}));
        request.workspace_id = profile.personal_workspace_id().to_owned();
        let (result, origin) = invoke_for_profile(
            &profile,
            "a".repeat(64).as_str(),
            "Source A",
            &request,
            &beichen,
            NOW,
        )
        .expect("trusted entry operates A");
        assert_eq!(origin, None);
        assert_eq!(result.data["source_owner_id"], "a".repeat(64));
        assert_eq!(result.data["source_owner_display_name"], "Source A");
        assert!(
            profile
                .paths()
                .personal_workspace_directory()
                .join("pixel-room/room.sqlite3")
                .is_file()
        );
        assert_eq!(
            invoke_for_profile(
                &profile,
                "c".repeat(64).as_str(),
                "Entry B",
                &request,
                &beichen,
                NOW
            )
            .expect_err("B cannot replace A"),
            "pixel_room.owner_mismatch"
        );
        request.workspace_id = "d".repeat(32);
        assert_eq!(
            invoke_for_profile(
                &profile,
                "a".repeat(64).as_str(),
                "Source A",
                &request,
                &beichen,
                NOW
            )
            .expect_err("foreign workspace"),
            "pixel_room.owner_mismatch"
        );
    }

    #[test]
    fn missing_published_never_reads_draft_and_missing_draft_tracks_its_published_source() {
        let fixture = Fixture::new();
        let mut draft = default_world(&fixture.0).expect("preset");
        draft["name"] = json!("Unpublished layout");
        fixture.save(&draft, 0, "draft").expect("draft save");
        let (published, range) = fixture.read("published");
        assert_ne!(published["name"], draft["name"]);
        assert_eq!(published["revision"], 0);
        assert_eq!(range["source_channel"], "published");
        assert_eq!(range["source_revision"], 0);
        assert!(
            !fixture
                .invoke("pixel_room.source", json!({}))
                .expect("source")["has_world"]
                .is_null()
        );
        let second = Fixture::new();
        let mut formal = default_world(&second.0).expect("preset");
        formal["name"] = json!("正式世界");
        second.save(&formal, 0, "publish").expect("publish");
        let (raw_draft, range) = second.read("draft");
        assert_eq!(raw_draft["revision"], 1);
        assert_eq!(range["revision"], 0);
        assert_eq!(range["source_revision"], 1);
        assert_eq!(range["source_channel"], "published");
        let connection = open_store(&second.0.directory).expect("store");
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM documents WHERE channel='draft'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .expect("no manufactured draft"),
            0
        );
    }

    #[test]
    fn portal_free_spaces_publish_with_one_safe_entry_and_preserve_unfinished_drafts() {
        let fixture = Fixture::new();
        let mut world = default_world(&fixture.0).expect("preset");
        for map in world["maps"].as_array_mut().expect("maps") {
            let columns = map["columns"].as_u64().expect("columns");
            let entry = map["entry"]["row"].as_u64().expect("row") * columns
                + map["entry"]["column"].as_u64().expect("column");
            map["furniture"] = json!([]);
            map["portals"] = json!([]);
            for (index, tile) in map["tiles"]
                .as_array_mut()
                .expect("tiles")
                .iter_mut()
                .enumerate()
            {
                tile["walkableOverride"] = json!(index as u64 == entry);
            }
        }
        fixture
            .save(&world, 0, "publish")
            .expect("list-only spaces publish");
        let (published, _) = fixture.read("published");
        assert!(
            published["maps"]
                .as_array()
                .expect("all maps")
                .iter()
                .all(|map| map["portals"] == json!([]))
        );
        assert_eq!(published["maps"], world["maps"]);
        let mut draft = published.clone();
        draft["maps"][0]["tiles"]
            .as_array_mut()
            .expect("tiles")
            .iter_mut()
            .for_each(|tile| tile["walkableOverride"] = json!(false));
        fixture
            .save(&draft, 0, "draft")
            .expect("unfinished draft saves");
        assert_eq!(
            fixture
                .save(&draft, 1, "publish")
                .expect_err("unsafe entry cannot publish"),
            "pixel_room.world_invalid"
        );
        assert_eq!(fixture.read("published").0, published);
    }

    #[test]
    fn no_op_cas_and_replay_do_not_rewrite_the_document() {
        let fixture = Fixture::new();
        let mut world = default_world(&fixture.0).expect("preset");
        world["name"] = json!("Changed");
        assert_eq!(
            fixture.save(&world, 0, "draft").expect("save")["revision"],
            1
        );
        let connection = open_store(&fixture.0.directory).expect("store");
        connection.execute_batch("CREATE TABLE document_updates(n INTEGER); INSERT INTO document_updates VALUES(0); CREATE TRIGGER count_document_updates AFTER UPDATE ON documents BEGIN UPDATE document_updates SET n=n+1; END;").expect("write counter");
        assert_eq!(
            fixture.save(&world, 1, "draft").expect("no-op")["changed"],
            false
        );
        assert_eq!(
            fixture.save(&world, 0, "draft").expect_err("stale CAS"),
            "pixel_room.revision_conflict"
        );
        assert_eq!(
            connection
                .query_row("SELECT n FROM document_updates", [], |row| row
                    .get::<_, i64>(0))
                .expect("no document updates"),
            0
        );
        let request = fixture.request(
            "pixel_room.world_upload_abort",
            json!({"upload_id":"e".repeat(32)}),
        );
        let (first, first_origin) =
            invoke_source(&fixture.0, &request, Value::Null, NOW).expect("first mutation");
        let (second, second_origin) =
            invoke_source(&fixture.0, &request, Value::Null, NOW).expect("replay");
        assert_eq!(first, second);
        assert_eq!(first_origin, Some(IdempotencyResultOrigin::Executed));
        assert_eq!(second_origin, Some(IdempotencyResultOrigin::Reused));
        let mut changed = request.clone();
        changed.arguments["upload_id"] = json!("f".repeat(32));
        assert_eq!(
            invoke_source(&fixture.0, &changed, Value::Null, NOW)
                .expect_err("fingerprint conflict"),
            "remote.idempotency_conflict"
        );
    }

    #[test]
    fn failed_last_fragment_preserves_the_confirmed_document_and_partial_transfer() {
        let fixture = Fixture::new();
        let mut world = default_world(&fixture.0).expect("preset");
        world["name"] = json!("Confirmed");
        fixture.save(&world, 0, "draft").expect("confirmed");
        let upload = "f".repeat(32);
        fixture.invoke("pixel_room.world_write_part", json!({"upload_id":upload,"mode":"draft","expected_revision":1,"part_index":0,"part_count":2,"total_byte_length":2,"fragment":"{"})).expect("first incomplete fragment");
        assert_eq!(fixture.invoke("pixel_room.world_write_part", json!({"upload_id":upload,"mode":"draft","expected_revision":1,"part_index":1,"part_count":2,"total_byte_length":2,"fragment":"!"})).expect_err("broken final JSON"), "pixel_room.world_invalid");
        let connection = open_store(&fixture.0.directory).expect("store");
        assert_eq!(
            load_world(&connection, &fixture.0, "draft")
                .expect("retained")
                .0["name"],
            "Confirmed"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT received_parts FROM world_uploads WHERE upload_id=?1",
                    [&upload],
                    |row| row.get::<_, i64>(0)
                )
                .expect("remaining first fragment"),
            1
        );
        assert_eq!(fixture.read("draft").0["revision"], 1);
    }

    #[test]
    fn publishing_an_old_layout_preserves_the_latest_shared_content() {
        let fixture = Fixture::new();
        let mut world = default_world(&fixture.0).expect("preset");
        world["name"] = json!("Published room");
        fixture.save(&world, 0, "publish").expect("P1");
        let mut old_layout = fixture.read("published").0;
        let mut shared = old_layout.clone();
        shared["maps"][0]["furniture"][0]["content"] = json!([{"id":"note","authorId":fixture.0.owner_id,"authorName":"Source A","createdAt":"1970-01-01T00:00:00.000Z","content":{"kind":"text","text":"Latest public note"}}]);
        shared["maps"][0]["furniture"][0]["currentContentId"] = json!("note");
        shared["maps"][0]["furniture"][0]["switchedBy"] =
            json!({"memberId":fixture.0.owner_id,"displayName":"Source A"});
        fixture.save(&shared, 1, "shared").expect("P2 content");
        old_layout["maps"][0]["name"] = json!("New layout name");
        fixture
            .save(&old_layout, 2, "publish")
            .expect("P3 old draft publish");
        let formal = fixture.read("published").0;
        assert_eq!(
            formal["maps"][0]["furniture"][0]["content"][0]["content"]["text"],
            "Latest public note"
        );
        assert_eq!(
            formal["maps"][0]["furniture"][0]["currentContentId"],
            "note"
        );
        assert_eq!(formal["maps"][0]["name"], "New layout name");
    }

    #[test]
    fn imported_images_survive_draft_references_and_undo_grace() {
        let fixture = Fixture::new();
        let asset = fixture.import_image(b"fixture image bytes");
        let mut world = default_world(&fixture.0).expect("preset");
        world["avatars"][0]["image"] = asset_image(&asset);
        fixture.save(&world, 0, "draft").expect("adopt image");
        let mut connection = open_store(&fixture.0.directory).expect("store");
        assert_eq!(
            connection
                .query_row(
                    "SELECT lease_expires_ms FROM assets WHERE asset_id=?1",
                    [&asset],
                    |row| row.get::<_, Option<u64>>(0)
                )
                .expect("referenced"),
            None
        );
        let plain = default_world(&fixture.0).expect("preset");
        fixture.save(&plain, 1, "draft").expect("replace avatar");
        assert_eq!(
            connection
                .query_row(
                    "SELECT lease_expires_ms FROM assets WHERE asset_id=?1",
                    [&asset],
                    |row| row.get::<_, u64>(0)
                )
                .expect("undo grace"),
            NOW + UNREFERENCED_ASSET_GRACE_MS
        );
        fixture
            .save(&world, 2, "draft")
            .expect("undo still resolves A");
        let tx = connection.transaction().expect("maintenance");
        gc_assets(&tx, NOW + 2 * UNREFERENCED_ASSET_GRACE_MS).expect("live draft protected");
        tx.commit().expect("commit maintenance");
        assert_eq!(
            fixture
                .invoke(
                    "pixel_room.image_read",
                    json!({"asset_id":asset,"byte_offset":0,"max_bytes":16384})
                )
                .expect("image read")["next_byte_offset"],
            Value::Null
        );
    }

    #[test]
    fn upload_start_reclaims_expired_orphans_even_when_the_first_quota_attempt_fails() {
        let fixture = Fixture::new();
        let connection = open_store(&fixture.0.directory).expect("store");
        // Quota accounting is independent from image decoding; compact rows model the full quota.
        for index in 0..16 {
            connection
                .execute(
                    "INSERT INTO assets VALUES(?1,'image/png','quota.png',16777216,?2,x'00',?3)",
                    params![
                        format!("{:032x}", 100_000 + index),
                        sql_number(NOW).expect("time"),
                        if index == 0 {
                            NOW - 1
                        } else {
                            NOW + TRANSFER_TTL_MS
                        }
                    ],
                )
                .expect("quota row");
        }
        let request = fixture.request("pixel_room.image_upload_begin", json!({"mime_type":"image/png","display_name":"max.png","total_byte_length":IMAGE_MAX_BYTES,"sha256":"1".repeat(64)}));
        let started = invoke_source(&fixture.0, &request, Value::Null, NOW)
            .expect("expired full-size orphan frees room");
        assert!(started.0["upload_id"].is_string());
        connection
            .execute(
                "UPDATE assets SET lease_expires_ms=?1",
                [sql_number(NOW - 1).expect("time")],
            )
            .expect("expire remaining");
        connection
            .execute("UPDATE assets SET total_bytes=1", [])
            .expect("many small-accounting expired rows");
        for index in 0..300 {
            connection
                .execute(
                    "INSERT INTO assets VALUES(?1,'image/png','small.png',1,?2,x'00',?3)",
                    params![
                        format!("{:032x}", 200_000 + index),
                        sql_number(NOW).expect("time"),
                        sql_number(NOW - 1).expect("time")
                    ],
                )
                .expect("small orphan");
        }
        connection
            .execute(
                "INSERT INTO assets VALUES(?1,'image/png','live.png',16777216,?2,x'00',?3)",
                params![
                    "f".repeat(32),
                    sql_number(NOW).expect("time"),
                    sql_number(NOW + TRANSFER_TTL_MS).expect("time")
                ],
            )
            .expect("live row");
        for index in 0..14 {
            connection
                .execute(
                    "INSERT INTO assets VALUES(?1,'image/png','live.png',16777216,?2,x'00',?3)",
                    params![
                        format!("{:032x}", 300_000 + index),
                        sql_number(NOW).expect("time"),
                        sql_number(NOW + TRANSFER_TTL_MS).expect("time")
                    ],
                )
                .expect("live quota");
        }
        let second = fixture.request("pixel_room.image_upload_begin", json!({"mime_type":"image/png","display_name":"max.png","total_byte_length":IMAGE_MAX_BYTES,"sha256":"2".repeat(64)}));
        assert_eq!(
            invoke_source(&fixture.0, &second, Value::Null, NOW)
                .expect_err("bounded cleanup did not yet free all small rows"),
            "pixel_room.asset_quota_exceeded"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM assets WHERE lease_expires_ms<?1",
                    [sql_number(NOW).expect("time")],
                    |row| row.get::<_, i64>(0)
                )
                .expect("failed start commits only cleanup"),
            59
        );
    }

    #[test]
    fn maximum_image_last_part_finish_and_world_save_fit_the_replay_budget() {
        assert!(
            REPLAY_LIMIT as usize > IMAGE_QUOTA_BYTES as usize / IMAGE_FRAGMENT_BYTES + 128 + 64
        );
        let fixture = Fixture::new();
        let bytes = vec![7_u8; IMAGE_MAX_BYTES];
        let begin = fixture.invoke("pixel_room.image_upload_begin", json!({"mime_type":"image/png","display_name":"maximum.png","total_byte_length":bytes.len(),"sha256":format!("{:x}",Sha256::digest(&bytes))})).expect("begin max image");
        let upload = begin["upload_id"].as_str().expect("upload id");
        let mut connection = open_store(&fixture.0.directory).expect("store");
        let tx = connection
            .transaction()
            .expect("seed previous real fragments");
        for index in 0..1023 {
            tx.execute(
                "INSERT INTO image_parts VALUES(?1,?2,?3)",
                params![
                    upload,
                    index,
                    &bytes[index * IMAGE_FRAGMENT_BYTES..(index + 1) * IMAGE_FRAGMENT_BYTES]
                ],
            )
            .expect("real 16KiB fragment");
            tx.execute(
                "INSERT INTO replays VALUES(?1,?2,'null',?3)",
                params![
                    format!("{:032x}", 400_000 + index),
                    "1".repeat(64),
                    sql_number(NOW + REPLAY_TTL_MS).expect("time")
                ],
            )
            .expect("prior fragment replay");
        }
        tx.execute(
            "UPDATE image_uploads SET received_parts=1023,received_bytes=?2 WHERE upload_id=?1",
            params![upload, IMAGE_MAX_BYTES - IMAGE_FRAGMENT_BYTES],
        )
        .expect("previous fragments committed");
        tx.commit().expect("commit seed");
        fixture.invoke("pixel_room.image_upload_part", json!({"upload_id":upload,"part_index":1023,"bytes_base64":Base64UrlUnpadded::encode_string(&bytes[IMAGE_MAX_BYTES-IMAGE_FRAGMENT_BYTES..])})).expect("last legal fragment does not exhaust replay capacity");
        let finish = fixture
            .invoke(
                "pixel_room.image_upload_finish",
                json!({"upload_id":upload}),
            )
            .expect("max image verified and committed");
        let mut world = default_world(&fixture.0).expect("preset");
        world["avatars"][0]["image"] =
            asset_image(finish["asset"]["assetRef"].as_str().expect("asset"));
        fixture
            .save(&world, 0, "draft")
            .expect("adopt max image after 1024 fragments");
        assert_eq!(finish["asset"]["sizeBytes"], IMAGE_MAX_BYTES);
    }

    #[test]
    fn corrupt_store_and_failed_image_hash_are_not_silently_replaced() {
        let fixture = Fixture::new();
        let begin = fixture.invoke("pixel_room.image_upload_begin", json!({"mime_type":"image/png","display_name":"bad.png","total_byte_length":1,"sha256":"1".repeat(64)})).expect("begin");
        fixture.invoke("pixel_room.image_upload_part", json!({"upload_id":begin["upload_id"],"part_index":0,"bytes_base64":Base64UrlUnpadded::encode_string(&[0])})).expect("part");
        assert_eq!(
            fixture
                .invoke(
                    "pixel_room.image_upload_finish",
                    json!({"upload_id":begin["upload_id"]})
                )
                .expect_err("bad hash"),
            "pixel_room.asset_integrity_mismatch"
        );
        let connection = open_store(&fixture.0.directory).expect("store");
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM assets", [], |row| row
                    .get::<_, i64>(0))
                .expect("not promoted"),
            0
        );
        connection
            .execute("INSERT INTO documents VALUES('draft',1,'{broken')", [])
            .expect("damaged store fixture");
        let world = default_world(&fixture.0).expect("preset");
        assert_eq!(
            fixture
                .save(&world, 1, "draft")
                .expect_err("bad stored world"),
            "pixel_room.storage_corrupt"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT world_json FROM documents WHERE channel='draft'",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .expect("corruption retained"),
            "{broken"
        );
    }

    #[test]
    fn activity_read_is_passive_and_does_not_create_room_storage() {
        let fixture = Fixture::new();
        let data_root = DataRootLayout::initialize(
            &std::env::current_exe().expect("exe"),
            Some(&fixture.0.directory.join("data")),
        )
        .expect("data root");
        let beichen = DesktopBeichenState::new(data_root);
        let before = beichen.process_presence_snapshot().expect("before");
        let activity = activity_projection(&beichen, NOW).expect("passive projection");
        let request = fixture.request("pixel_room.activity", json!({}));
        let (result, _) =
            invoke_source(&fixture.0, &request, activity, NOW).expect("activity read");
        assert_eq!(result["projection"]["beichen"]["state"], "away");
        assert_eq!(beichen.process_presence_snapshot().expect("after"), before);
        assert!(!fixture.0.directory.join("room.sqlite3").exists());
    }

    #[test]
    fn fresh_presets_and_personal_character_events_remain_owned_by_the_source() {
        let fixture = Fixture::new();
        let mut world = default_world(&fixture.0).expect("new preset");
        validate_pixel_room_world_document(&world, true).expect("new preset publishes");
        assert_eq!(world["ownerId"], fixture.0.owner_id);
        assert_eq!(
            world["avatars"]
                .as_array()
                .expect("only owner and local AI")
                .len(),
            2
        );
        assert!(
            world["maps"]
                .as_array()
                .expect("maps")
                .iter()
                .all(|map| map["ownership"]["ownerId"] == fixture.0.owner_id)
        );
        let asset = fixture.import_image(b"personal directional image");
        world["avatars"][0]["directionImages"]["left"] = asset_image(&asset);
        world["characterDefinitions"] = json!([{"id":"source-character","ownerId":fixture.0.owner_id,"name":"Source character","image":asset_image(&asset),"characterAnimations":{"idle":{"frames":[],"directions":{"up":[asset_image(&asset)]},"frameDurationMs":1000,"loop":true}},"contactPoints":{"sit":{"down":{"x":0.5,"y":0.8}}}}]);
        assert_eq!(
            fixture
                .save(&world, 0, "shared")
                .expect("shared appearance event")["revision"],
            1
        );
        let saved = fixture.read("published").0;
        assert_eq!(saved["characterDefinitions"], world["characterDefinitions"]);
        assert_eq!(
            saved["avatars"][0]["directionImages"]["left"],
            asset_image(&asset)
        );
        let mut connection = open_store(&fixture.0.directory).expect("source store");
        let tx = connection.transaction().expect("GC");
        gc_assets(&tx, NOW + 2 * UNREFERENCED_ASSET_GRACE_MS)
            .expect("all extended references protected");
        tx.commit().expect("commit");
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM assets WHERE asset_id=?1",
                    [&asset],
                    |row| row.get::<_, i64>(0)
                )
                .expect("image retained"),
            1
        );
        world["characterDefinitions"][0]["ownerId"] = json!("operating-device-b");
        assert_eq!(
            fixture
                .save(&world, 1, "shared")
                .expect_err("B cannot become an A actor"),
            "pixel_room.owner_mismatch"
        );
        assert_eq!(fixture.read("published").0, saved);
    }
}
