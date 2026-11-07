use yichen_contracts::ServerPixelRoomWorldPresenceDraft;
use yichen_server::validate_pixel_room_beichen_position;

use super::*;

pub(super) const SCHEMA: &str = "CREATE TABLE beichen_placement(singleton INTEGER PRIMARY KEY CHECK(singleton=1),presence_json TEXT NOT NULL CHECK(length(CAST(presence_json AS BLOB))<=4096),updated_ms INTEGER NOT NULL CHECK(updated_ms>0));";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PositionCommand {
    pub mutation_id: String,
    pub presence: ServerPixelRoomWorldPresenceDraft,
}

pub(super) fn upgrade_store(connection: &Connection) -> Result<(), &'static str> {
    connection
        .execute_batch(&format!(
            "BEGIN IMMEDIATE;{SCHEMA}PRAGMA user_version=4;COMMIT;"
        ))
        .map_err(db_error)
}

pub(super) fn stored_position(
    connection: Option<&Connection>,
) -> Result<Option<(ServerPixelRoomWorldPresenceDraft, u64)>, &'static str> {
    let Some(connection) = connection else {
        return Ok(None);
    };
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_error)?;
    if matches!(version, 1 | 2 | 3) {
        return Ok(None);
    }
    if !matches!(version, 4 | 5 | 6) {
        return Err(if version > 6 {
            "pixel_room.future_version"
        } else {
            "pixel_room.storage_corrupt"
        });
    }
    let stored: Option<(String, u64)> = connection
        .query_row(
            "SELECT presence_json,updated_ms FROM beichen_placement WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    stored
        .map(|(encoded, updated)| {
            let presence: ServerPixelRoomWorldPresenceDraft =
                serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?;
            presence
                .validate()
                .map_err(|_| "pixel_room.storage_corrupt")?;
            if updated == 0 {
                return Err("pixel_room.storage_corrupt");
            }
            Ok((presence, updated))
        })
        .transpose()
}

pub(super) fn read(source: &Source) -> Result<Value, &'static str> {
    let snapshot = publication::load_publication(source)?;
    let connection = publication::existing_published_store(&source.directory)?;
    let updated = stored_position(connection.as_ref())?.map_or(0, |(_, updated)| updated);
    let presence = snapshot
        .world
        .owner_beichen_position()
        .map_err(|_| "pixel_room.storage_corrupt")?;
    Ok(
        json!({"position":{"source_owner_id":source.owner_id,"workspace_id":source.workspace_id,
        "presence":presence,"updated_at_unix_ms":updated}}),
    )
}

pub(super) fn command(
    tx: &Transaction<'_>,
    source: &Source,
    request: PositionCommand,
    now: u64,
    expected_revision: Option<u64>,
    native_roster:Option<&yichen_contracts::PdiPersonalRosterV1>,
) -> Result<Value, &'static str> {
    lower_hex(&request.mutation_id, 32)?;
    let stored: Option<(u64, String)> = tx
        .query_row(
            "SELECT revision,world_json FROM documents WHERE channel='published'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error)?;
    let (revision, world): (u64, Value) = match stored {
        Some((revision, encoded)) => (
            revision,
            serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")?,
        ),
        None => (0, default_world(source)?),
    };
    if world["revision"].as_u64() != Some(revision) {
        return Err("pixel_room.storage_corrupt");
    }
    shared::require_published_source(source, &world)?;
    if expected_revision.is_some_and(|expected| expected != revision) {
        return Err("pixel_room.revision_conflict");
    }
    validate_pixel_room_beichen_position(&world, &request.presence)
        .map_err(|_| "pixel_room.beichen_target_invalid")?;
    if let Some(roster)=native_roster{
        let published=yichen_server::PixelRoomPublishedWorld::new(&source.owner_id,&source.workspace_id,revision,
            serde_json::to_string(&world).map_err(|_|"pixel_room.storage_corrupt")?).map_err(|_|"pixel_room.storage_corrupt")?
            .with_owner_beichen_position(stored_position(Some(tx))?.map(|(position,_)|position));
        let positions=super::personal_sources::positions_for_roster(roster,&published,Some(tx),now)?;
        published.with_personal_beichen_positions(positions).map_err(|_|"pixel_room.storage_corrupt")?
            .validate_personal_beichen_position_capacity(&request.presence,"beichen").map_err(crate::remote_capability_adapter::map_pixel_room_error)?;
    }
    let mut presence = request.presence;
    presence.status_text.clear();
    let encoded = serde_json::to_string(&presence).map_err(|_| "pixel_room.invalid_payload")?;
    if encoded.len() > 4096 {
        return Err("pixel_room.invalid_payload");
    }
    tx.execute("INSERT INTO beichen_placement(singleton,presence_json,updated_ms) VALUES(1,?1,?2) ON CONFLICT(singleton) DO UPDATE SET presence_json=excluded.presence_json,updated_ms=excluded.updated_ms",
        params![encoded, sql_number(now)?]).map_err(db_error)?;
    Ok(
        json!({"position":{"source_owner_id":source.owner_id,"workspace_id":source.workspace_id,
        "presence":presence,"updated_at_unix_ms":now}}),
    )
}

pub(crate) fn invoke_with_guard(
    app: &AppHandle,
    scope: &crate::auth::AuthenticatedInterconnectScope,
    profile: &IdentityLocalProfile,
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
    // This guard is also used by remote PersonalDeviceLink. New Host-managed
    // source positions are accepted only by the dedicated native command.
    if request.action=="pixel_room.personal_sources" {
        return super::personal_sources::invoke_native(app,scope,request,now);
    }
    if super::personal_sources::is_native_action(&request.action) {
        return Err("pixel_room.local_owner_required");
    }
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let owner_id = scope.native.owner_person_id.as_str();
    let owner_name = scope.native.display_name.as_str();
    if request.action != "pixel_room.beichen_position_command" {
        return invoke_for_profile(profile, owner_id, owner_name, request, beichen, now);
    }
    request
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    if now == 0 {
        return Err("pixel_room.operation_unsupported");
    }
    if profile.person_id().as_str() != owner_id
        || profile.personal_workspace_id() != request.workspace_id
        || request.content_id != "system.pixel_room"
        || request.effect != RemoteRequestEffect::Mutation
    {
        return Err("pixel_room.owner_mismatch");
    }
    let input: PositionCommand = decode(&request.arguments)?;
    let source = Source {
        owner_id: owner_id.to_owned(),
        owner_name: owner_name.to_owned(),
        workspace_id: profile.personal_workspace_id().to_owned(),
        directory: profile
            .paths()
            .personal_workspace_directory()
            .join("pixel-room"),
    };
    let replay = || {
        identity.check_interconnect_scope(scope)?;
        let replay = position_replay(&source, request, now)?;
        identity.check_interconnect_scope(scope)?;
        Ok(replay.map(|data| {
            (
                WorkspaceRemoteCapabilityInvokeResult {
                    content_id: request.content_id.clone(),
                    action: request.action.clone(),
                    data,
                },
                Some(IdempotencyResultOrigin::Reused),
            )
        }))
    };
    if let Some(result) = replay()? {
        return Ok(result);
    }
    let published = publication::load_publication(&source)?;
    let roster=crate::interconnect_runtime::pdi::native_personal_roster(app,scope).map_err(|(code,_)|code)?;
    crate::local_server_capability::with_owner_beichen_position_reservation(
        app,
        &published.world,
        &input.mutation_id,
        input.presence,
        replay,
        || {
            identity.check_interconnect_scope(scope)?;
            invoke_for_profile_with_position_revision(
                profile,
                owner_id,
                owner_name,
                request,
                beichen,
                now,
                Some(published.world.revision()),
                Some(&roster),
            )
        },
    )
}

fn position_replay(
    source: &Source,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    now: u64,
) -> Result<Option<Value>, &'static str> {
    let (mutation_id, fingerprint) = mutation_identity(request)?;
    let Some(connection) = publication::existing_published_store(&source.directory)? else {
        return Ok(None);
    };
    mutation_replay(&connection, mutation_id, &fingerprint, Some(now))
}

#[cfg(test)]
#[path = "personal_pixel_beichen_position_tests.rs"]
mod tests;
