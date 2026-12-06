use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::OnceLock;

use serde_json::{Value, json};
use yichen_contracts::{
    SERVER_PIXEL_ROOM_WORLD_MAX_BYTES, ServerPixelRoomBeichenPlacementIntent,
    ServerPixelRoomWorldPresenceDraft, ServerPixelRoomWorldActorKind, ServerPixelRoomWorldChannel,
    ServerPixelRoomWorldCharacterAction, ServerPixelRoomWorldDirection, ServerPixelRoomWorldPoint,
    ServerPixelRoomWorldPose, ServerPixelRoomWorldPresence, ServerPixelRoomWorldPresencePage,
    ServerPixelRoomWorldPresenceUpdateRequest, ServerPixelRoomWorldPresenceUpdateResult,
    ServerPixelRoomWorldReadRange, ServerPixelRoomWorldReadRequest, ServerPixelRoomWorldSaveMode,
    ServerPixelRoomWorldUploadAbortRequest, ServerPixelRoomWorldWritePartRequest,
    ServerPixelRoomWorldWriteProgress,
};

use super::*;

#[path = "pixel_room_publication.rs"]
mod publication;
pub use publication::{PixelRoomPublishedWorld, ServerPixelRoomPublicationBinding};
#[path = "pixel_room_beichen_position.rs"]
mod beichen_position;
pub use beichen_position::{initial_pixel_room_beichen_position, resolve_pixel_room_beichen_position,
    validate_pixel_room_beichen_position, PixelRoomBeichenReservationError};
#[path = "pixel_room_appearance.rs"]
mod appearance;
pub use appearance::{compute_pixel_ai_appearance_version, compute_personal_pixel_ai_appearance_version,
    validate_pixel_ai_appearance, validate_personal_pixel_ai_appearance,
    PIXEL_AI_APPEARANCE_MAX_BYTES, PIXEL_AI_APPEARANCE_MAX_ASSETS};

const WORLD_UPLOAD_TTL_MS: u64 = 60 * 60 * 1_000;
const DIRECTIONS: &[&str] = &["down", "left", "up", "right"];
const CHARACTER_ACTIONS: &[&str] = &[
    "idle",
    "walk",
    "sit",
    "lie",
    "work",
    "work-seated",
    "exercise",
];
const WORLD_TEMPLATE: &str =
    include_str!("../../../apps/yichen-desktop-ui/src/modules/pixel-room/world-template.json");
impl PostgresPixelRoomStore {
    pub fn world_abort_upload_idempotent(&self, request: &ServerPixelRoomWorldUploadAbortRequest, idempotency: &IdempotencyContext, replay_expires_at_unix_ms: u64) -> Result<(bool, IdempotencyResultOrigin), ServerPixelRoomError> {
        request.validate().map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(idempotency, &request.mutation_id, request.updated_at_unix_ms, replay_expires_at_unix_ms)?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(&mut tx, &request.session.workspace_id, &request.session.member_id, idempotency)?;
        let context = load_member_context(&mut tx, &request.session, request.updated_at_unix_ms, true)?;
        if let Some(result) = begin_replay::<bool>(&mut tx, &context, idempotency, request.updated_at_unix_ms)? { tx.commit().map_err(|_| ServerPixelRoomError::database())?; return Ok((result, IdempotencyResultOrigin::Reused)); }
        let removed = tx.execute("DELETE FROM yichen_server.pixel_room_world_uploads WHERE workspace_id=$1 AND owner_member_id=$2 AND upload_id=$3", &[&context.workspace_id, &context.member_id, &request.upload_id]).map_err(|_| ServerPixelRoomError::database())? > 0;
        finish_replay(&mut tx, &context, idempotency, &removed, request.updated_at_unix_ms, replay_expires_at_unix_ms)?;
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok((removed, IdempotencyResultOrigin::Executed))
    }
    pub fn world_presences(
        &self,
        request: &ServerPixelRoomPresenceListRequest,
    ) -> Result<ServerPixelRoomWorldPresencePage, ServerPixelRoomError> {
        request.validate().map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| ServerPixelRoomError::database())?;
        let context = load_member_context(&mut tx, &request.session, request.now_unix_ms, false)?;
        ensure_member_rooms(&mut tx, &context, request.now_unix_ms)?;
        let (world, revision) = load_world(&mut tx, &context, "published")?;
        let members = tx.query("SELECT member_id,display_name FROM yichen_server.members WHERE workspace_id=$1 AND status='active' ORDER BY member_id LIMIT 31", &[&context.workspace_id]).map_err(|_| ServerPixelRoomError::database())?;
        if members.len() > 30 {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetQuotaExceeded,
            ));
        }
        let rows = tx.query("SELECT member_id,actor_kind,map_id,column_index,row_index,pose,status_text,furniture_instance_id,use_point_id,updated_at_unix_ms,expires_at_unix_ms,direction,character_action FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 ORDER BY member_id,actor_kind", &[&context.workspace_id]).map_err(|_| ServerPixelRoomError::database())?;
        let mut actors = Vec::with_capacity(members.len() * 2 + 1);
        for member in &members {
            let member_id: String = member.get(0);
            let display_name: String = member.get(1);
            for kind in [ServerPixelRoomWorldActorKind::Member, ServerPixelRoomWorldActorKind::Beichen] {
                let row = rows.iter().find(|row| row.get::<_, String>(0) == member_id && row.get::<_, String>(1) == actor_kind_name(kind));
                if kind == ServerPixelRoomWorldActorKind::Beichen && row.is_none() { continue; }
                let fallback = member_default_map(&world, &member_id)?;
                let mut map = fallback;
                let mut position = point(&map["entry"])?;
                let mut pose = ServerPixelRoomWorldPose::Lying;
                let mut direction = None;
                let mut action = None;
                let mut status_text = "睡觉中".to_owned();
                let mut furniture_instance_id = None;
                let mut use_point_id = None;
                let mut updated_at_unix_ms = 0;
                let mut expires_at_unix_ms = request.now_unix_ms;
                if let Some(row) = row {
                    updated_at_unix_ms = from_i64(row.get(9))?;
                    expires_at_unix_ms = from_i64(row.get(10))?;
                    if expires_at_unix_ms > request.now_unix_ms && expires_at_unix_ms > updated_at_unix_ms {
                        let map_id: String = row.get(2);
                        if let Some(stored_map) = array(&world, "maps", 1, 32)?.iter().find(|map| map["id"] == map_id) {
                            map = stored_map;
                            let stored_point = (usize::from(from_i16(row.get(3))?), usize::from(from_i16(row.get(4))?));
                            let seat: Option<String> = row.get(7);
                            let use_point: Option<String> = row.get(8);
                            if seat.as_ref().zip(use_point.as_ref()).is_some_and(|(seat, use_point)| furniture_use_point(&world, map, seat, use_point).ok().is_some_and(|point| point.0 == stored_point)) {
                                position = stored_point;
                                furniture_instance_id = seat;
                                use_point_id = use_point;
                            } else { position = nearest_walkable(&world, map, stored_point)?; }
                            pose = parse_pose(row.get::<_, String>(5).as_str())?;
                            direction = row
                                .get::<_, Option<String>>(11)
                                .as_deref()
                                .map(parse_direction)
                                .transpose()?;
                            action = row
                                .get::<_, Option<String>>(12)
                                .as_deref()
                                .map(parse_character_action)
                                .transpose()?;
                            status_text = row.get(6);
                        }
                    }
                }
                actors.push(ServerPixelRoomWorldPresence {
                    actor_id: actor_id(kind, &member_id),
                    member_id: Some(member_id.clone()),
                    display_name: if kind == ServerPixelRoomWorldActorKind::Member { display_name.clone() } else { format!("北辰 · {}", display_name.chars().take(120).collect::<String>()) },
                    owner_label: display_name.clone(),
                    map_id: identifier(map, "id")?.to_owned(),
                    position: world_point(position),
                    pose,
                    direction,
                    action,
                    status_text,
                    furniture_instance_id,
                    use_point_id,
                    updated_at_unix_ms,
                    expires_at_unix_ms: Some(expires_at_unix_ms),
                    appearance_version: None,
                });
            }
        }
        let mut activity = None;
        let mut status = None;
        let mut updated = None;
        if let Some(row) = tx.query_opt("SELECT activity,status_text,updated_at_unix_ms FROM yichen_server.pixel_room_system_presence WHERE workspace_id=$1 AND actor_id='beichen'", &[&context.workspace_id]).map_err(|_| ServerPixelRoomError::database())? {
            let home = array(&world, "maps", 1, 32)?.iter().find(|map| map["ownership"]["kind"] == "public").ok_or_else(ServerPixelRoomError::corrupt)?;
            let projection = parse_presence_activity(row.get::<_, String>(0).as_str())?;
            let text: String = row.get(1);
            let timestamp = from_i64(row.get(2))?;
            actors.push(ServerPixelRoomWorldPresence { actor_id: "beichen:server".to_owned(), member_id: None, display_name: "北辰 · 服务器".to_owned(), owner_label: "服务器".to_owned(), map_id: identifier(home, "id")?.to_owned(), position: world_point(nearest_walkable(&world, home, point(&home["entry"])?)?), pose: ServerPixelRoomWorldPose::Standing, direction: Some(ServerPixelRoomWorldDirection::Down), action: Some(system_character_action(projection)), status_text: text.clone(), furniture_instance_id: None, use_point_id: None, updated_at_unix_ms: timestamp, expires_at_unix_ms: None, appearance_version: None });
            activity = Some(projection); status = Some(text); updated = Some(timestamp);
        }
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok(ServerPixelRoomWorldPresencePage {
            actors,
            current_member_id: context.member_id,
            world_revision: revision,
            server_now_unix_ms: Some(request.now_unix_ms),
            server_utc_offset_minutes: None,
            server_beichen_activity: activity,
            server_beichen_status_text: status,
            server_beichen_updated_at_unix_ms: updated,
        })
    }

    pub fn world_update_presence_idempotent(
        &self,
        request: &ServerPixelRoomWorldPresenceUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomWorldPresenceUpdateResult, IdempotencyResultOrigin), ServerPixelRoomError> {
        self.update_world_presence(request, idempotency, replay_expires_at_unix_ms, None)
    }

    pub fn published_world_update_presence_idempotent(
        &self,
        request: &ServerPixelRoomWorldPresenceUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
        source: &PixelRoomPublishedWorld,
    ) -> Result<(ServerPixelRoomWorldPresenceUpdateResult, IdempotencyResultOrigin), ServerPixelRoomError> {
        self.update_world_presence(request, idempotency, replay_expires_at_unix_ms, Some(source))
    }

    fn update_world_presence(
        &self,
        request: &ServerPixelRoomWorldPresenceUpdateRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
        source: Option<&PixelRoomPublishedWorld>,
    ) -> Result<(ServerPixelRoomWorldPresenceUpdateResult, IdempotencyResultOrigin), ServerPixelRoomError> {
        request.validate().map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(idempotency, &request.mutation_id, request.updated_at_unix_ms, replay_expires_at_unix_ms)?;
        let mut client = self.lock_client()?;
        let mut tx = client.transaction().map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(&mut tx, &request.session.workspace_id, &request.session.member_id, idempotency)?;
        let context = load_member_context(&mut tx, &request.session, request.updated_at_unix_ms, true)?;
        if let Some(source) = source {
            publication::require_source_binding(&mut tx, &context, source)?;
            if request.actor_kind == ServerPixelRoomWorldActorKind::Beichen && request.presence.is_some()
                && publication::load_publication_binding(&mut tx, context.clone())?.owner_member_id() == context.member_id {
                return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::StructureForbidden));
            }
        }
        if let Some(result) = begin_replay::<ServerPixelRoomWorldPresenceUpdateResult>(&mut tx, &context, idempotency, request.updated_at_unix_ms)? {
            tx.commit().map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        lock_world_scope(&mut tx, &context.workspace_id, "presence")?;
        let kind = actor_kind_name(request.actor_kind);
        let requested_update = to_i64(request.updated_at_unix_ms)?;
        let current_update = tx.query_opt("SELECT updated_at_unix_ms,beichen_position_initialized,beichen_position_updated_at_unix_ms FROM yichen_server.pixel_room_world_presence WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3", &[&context.workspace_id, &context.member_id, &kind]).map_err(|_| ServerPixelRoomError::database())?;
        let beichen_command = request.beichen_placement_intent == Some(ServerPixelRoomBeichenPlacementIntent::Command);
        let stale_intent = request.presence.is_some()
            && current_update.as_ref().is_some_and(|row| row.get::<_, i64>(if beichen_command { 2 } else { 0 }) > requested_update);
        let accepted = if stale_intent {
            false
        } else if let Some(requested_draft) = &request.presence {
            let legacy_world;
            let world = if let Some(source) = source {
                source.world()
            } else {
                legacy_world = load_world(&mut tx, &context, "published")?.0;
                &legacy_world
            };
            let draft = beichen_position::resolve_update(self, &mut tx, &context, world, source, request, requested_draft,
                current_update.as_ref().is_some_and(|row| row.get::<_, bool>(1)))?;
            let map = array(&world, "maps", 1, 32)?
                .iter()
                .find(|map| map["id"] == draft.map_id)
                .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
            let position = (
                usize::from(draft.position.column),
                usize::from(draft.position.row),
            );
            if let Some((instance_id, use_point_id)) = draft
                .furniture_instance_id
                .as_ref()
                .zip(draft.use_point_id.as_ref())
            {
                let (use_position, capacity) =
                    furniture_use_point(&world, map, instance_id, use_point_id)?;
                if use_position != position {
                    return Err(ServerPixelRoomError::invalid());
                }
                let restoring_beichen = request.actor_kind == ServerPixelRoomWorldActorKind::Beichen
                    && !beichen_command
                    && current_update.as_ref().is_some_and(|row| row.get::<_, bool>(1));
                // Restoring a fixed anchor may overlap; commands still reserve capacity.
                if !restoring_beichen {
                    let instance = array(map, "furniture", 0, 256)?
                        .iter()
                        .find(|instance| instance["id"] == instance_id.as_str())
                        .ok_or_else(ServerPixelRoomError::invalid)?;
                    let furniture_capacity = definition_for(&world, instance)?["capacity"].as_u64();
                    let (point_occupied, furniture_occupied) = beichen_position::seat_occupancy(self, &mut tx, &context, source, request,
                        &draft.map_id, instance_id, use_point_id)?;
                    if point_occupied >= capacity as i64
                        || furniture_capacity
                            .is_some_and(|capacity| furniture_occupied >= capacity as i64)
                    {
                        return Err(ServerPixelRoomError::new(
                            ServerPixelRoomErrorKind::FurnitureOccupied,
                        ));
                    }
                }
            } else if !walkable(&world, map, position)? {
                return Err(ServerPixelRoomError::invalid());
            }
            let updated = if beichen_command {
                current_update.as_ref().map_or(requested_update, |row| row.get::<_, i64>(0).max(requested_update))
            } else { requested_update };
            let expires = to_i64(
                request
                    .updated_at_unix_ms
                    .checked_add(draft.ttl_ms)
                    .ok_or_else(ServerPixelRoomError::invalid)?,
            )?;
            tx.execute("DELETE FROM yichen_server.pixel_room_world_presence_views WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3 AND view_id IN (SELECT view_id FROM yichen_server.pixel_room_world_presence_views WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3 AND view_id<>$4 AND expires_at_unix_ms<=$5 ORDER BY updated_at_unix_ms DESC OFFSET 32)", &[&context.workspace_id, &context.member_id, &kind, &request.view_id, &updated]).map_err(|_| ServerPixelRoomError::database())?;
            let other_views: i64 = tx.query_one("SELECT count(*) FROM yichen_server.pixel_room_world_presence_views WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3 AND view_id<>$4 AND expires_at_unix_ms>$5", &[&context.workspace_id, &context.member_id, &kind, &request.view_id, &updated]).map_err(|_| ServerPixelRoomError::database())?.get(0);
            if other_views >= 8 {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::AssetQuotaExceeded,
                ));
            }
            let renewed = tx.execute("INSERT INTO yichen_server.pixel_room_world_presence_views (workspace_id,member_id,actor_kind,view_id,updated_at_unix_ms,expires_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (workspace_id,member_id,actor_kind,view_id) DO UPDATE SET updated_at_unix_ms=EXCLUDED.updated_at_unix_ms,expires_at_unix_ms=EXCLUDED.expires_at_unix_ms WHERE pixel_room_world_presence_views.updated_at_unix_ms<=EXCLUDED.updated_at_unix_ms", &[&context.workspace_id, &context.member_id, &kind, &request.view_id, &updated, &expires]).map_err(|_| ServerPixelRoomError::database())? > 0;
            if renewed {
                let direction = draft.direction.map(direction_name);
                let action = draft.action.map(character_action_name);
                let expires: i64 = tx.query_one("SELECT max(expires_at_unix_ms) FROM yichen_server.pixel_room_world_presence_views WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3", &[&context.workspace_id, &context.member_id, &kind]).map_err(|_| ServerPixelRoomError::database())?.get(0);
                let initialized = request.beichen_placement_intent.is_some()
                    || current_update.as_ref().is_some_and(|row| row.get::<_, bool>(1));
                let position_updated = if initialized && (beichen_command || !current_update.as_ref().is_some_and(|row| row.get::<_, bool>(1))) {
                    requested_update
                } else { current_update.as_ref().map_or(0, |row| row.get::<_, i64>(2)) };
                tx.execute("INSERT INTO yichen_server.pixel_room_world_presence (workspace_id,member_id,actor_kind,view_id,map_id,column_index,row_index,pose,status_text,furniture_instance_id,use_point_id,updated_at_unix_ms,expires_at_unix_ms,direction,character_action,beichen_position_initialized,beichen_position_updated_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17) ON CONFLICT (workspace_id,member_id,actor_kind) DO UPDATE SET view_id=EXCLUDED.view_id,map_id=EXCLUDED.map_id,column_index=EXCLUDED.column_index,row_index=EXCLUDED.row_index,pose=EXCLUDED.pose,status_text=EXCLUDED.status_text,furniture_instance_id=EXCLUDED.furniture_instance_id,use_point_id=EXCLUDED.use_point_id,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms,expires_at_unix_ms=EXCLUDED.expires_at_unix_ms,direction=EXCLUDED.direction,character_action=EXCLUDED.character_action,beichen_position_initialized=EXCLUDED.beichen_position_initialized,beichen_position_updated_at_unix_ms=EXCLUDED.beichen_position_updated_at_unix_ms WHERE pixel_room_world_presence.updated_at_unix_ms <= EXCLUDED.updated_at_unix_ms", &[&context.workspace_id, &context.member_id, &kind, &request.view_id, &draft.map_id, &(draft.position.column as i16), &(draft.position.row as i16), &pose_name(draft.pose), &draft.status_text, &draft.furniture_instance_id, &draft.use_point_id, &updated, &expires, &direction, &action, &initialized, &position_updated]).map_err(|_| ServerPixelRoomError::database())? > 0
            } else {
                false
            }
        } else {
            let updated = to_i64(request.updated_at_unix_ms)?;
            let closed = tx.execute("UPDATE yichen_server.pixel_room_world_presence_views SET expires_at_unix_ms=$5,updated_at_unix_ms=$5 WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3 AND view_id=$4 AND updated_at_unix_ms<=$5", &[&context.workspace_id, &context.member_id, &kind, &request.view_id, &updated]).map_err(|_| ServerPixelRoomError::database())? > 0;
            if closed {
                let remaining: Option<i64> = tx.query_one("SELECT max(expires_at_unix_ms) FROM yichen_server.pixel_room_world_presence_views WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3 AND expires_at_unix_ms>$4", &[&context.workspace_id, &context.member_id, &kind, &updated]).map_err(|_| ServerPixelRoomError::database())?.get(0);
                let expires = remaining.unwrap_or(updated);
                let offline = remaining.is_none() && request.actor_kind != ServerPixelRoomWorldActorKind::Beichen;
                tx.execute("UPDATE yichen_server.pixel_room_world_presence SET expires_at_unix_ms=$4,updated_at_unix_ms=CASE WHEN $5 THEN $4 ELSE updated_at_unix_ms END,furniture_instance_id=CASE WHEN $5 THEN NULL ELSE furniture_instance_id END,use_point_id=CASE WHEN $5 THEN NULL ELSE use_point_id END WHERE workspace_id=$1 AND member_id=$2 AND actor_kind=$3", &[&context.workspace_id, &context.member_id, &kind, &expires, &offline]).map_err(|_| ServerPixelRoomError::database())?;
            }
            closed
        };
        let result = ServerPixelRoomWorldPresenceUpdateResult { accepted };
        finish_replay(&mut tx, &context, idempotency, &result, request.updated_at_unix_ms, replay_expires_at_unix_ms)?;
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }

    pub fn world_read_range(
        &self,
        request: &ServerPixelRoomWorldReadRequest,
    ) -> Result<ServerPixelRoomWorldReadRange, ServerPixelRoomError> {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        let context = load_member_context(&mut tx, &request.session, request.now_unix_ms, false)?;
        if request.byte_offset == 0 { ensure_member_rooms(&mut tx, &context, request.now_unix_ms)?; }
        let scope = channel_scope(request.channel, &context.member_id);
        let row = match read_world_fragment(
            &mut tx,
            &context.workspace_id,
            &scope,
            request.byte_offset,
            request.max_bytes,
        )? {
            Some(row) => row,
            None => {
                load_world(&mut tx, &context, &scope)?;
                read_world_fragment(
                    &mut tx,
                    &context.workspace_id,
                    &scope,
                    request.byte_offset,
                    request.max_bytes,
                )?
                .ok_or_else(ServerPixelRoomError::corrupt)?
            }
        };
        let version = row.get::<_, Option<String>>(4).and_then(|version| version.parse::<u64>().ok());
        require_world_schema(version)?;
        let source_revision = from_i64(row.get(0))?;
        let source_channel = if row.get::<_, String>(3) == "published" {
            ServerPixelRoomWorldChannel::Published
        } else { ServerPixelRoomWorldChannel::Draft };
        let revision = if request.channel == ServerPixelRoomWorldChannel::Draft && source_channel == ServerPixelRoomWorldChannel::Published { 0 } else { source_revision };
        if request
            .expected_revision
            .is_some_and(|expected| expected != revision)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::RevisionConflict,
            ));
        }
        if request.expected_source_revision.is_some_and(|expected| expected != source_revision) {
            return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::RevisionConflict));
        }
        let total_length = row.get::<_, i32>(1) as usize;
        let bytes: Vec<u8> = row.get(2);
        let start = request.byte_offset as usize;
        if start > total_length {
            return Err(ServerPixelRoomError::invalid());
        }
        let valid_length = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err(ServerPixelRoomError::invalid()),
        };
        let fragment = std::str::from_utf8(&bytes[..valid_length])
            .map_err(|_| ServerPixelRoomError::invalid())?
            .to_owned();
        let end = start + valid_length;
        if end == start && start < total_length {
            return Err(ServerPixelRoomError::invalid());
        }
        let result = ServerPixelRoomWorldReadRange {
            revision,
            source_revision,
            source_channel,
            fragment,
            next_byte_offset: (end < total_length).then_some(end as u32),
            total_byte_length: total_length as u32,
            current_member_id: context.member_id,
            current_member_display_name: context.display_name,
            role_kind: context.role_kind,
            published_source: None,
            map_write_binding: None,
        };
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok(result)
    }

    pub fn world_write_part_idempotent(
        &self,
        request: &ServerPixelRoomWorldWritePartRequest,
        idempotency: &IdempotencyContext,
        replay_expires_at_unix_ms: u64,
    ) -> Result<(ServerPixelRoomWorldWriteProgress, IdempotencyResultOrigin), ServerPixelRoomError>
    {
        request
            .validate()
            .map_err(|_| ServerPixelRoomError::invalid())?;
        validate_idempotency(
            idempotency,
            &request.mutation_id,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        let mut client = self.lock_client()?;
        let mut tx = client
            .transaction()
            .map_err(|_| ServerPixelRoomError::database())?;
        lock_mutation(
            &mut tx,
            &request.session.workspace_id,
            &request.session.member_id,
            idempotency,
        )?;
        let context =
            load_member_context(&mut tx, &request.session, request.updated_at_unix_ms, true)?;
        if let Some(result) = begin_replay::<ServerPixelRoomWorldWriteProgress>(
            &mut tx,
            &context,
            idempotency,
            request.updated_at_unix_ms,
        )? {
            tx.commit().map_err(|_| ServerPixelRoomError::database())?;
            return Ok((result, IdempotencyResultOrigin::Reused));
        }
        lock_member_scope(&mut tx, &context.workspace_id, &context.member_id, "world-upload")?;
        tx.execute(
            "DELETE FROM yichen_server.pixel_room_world_uploads WHERE (workspace_id, upload_id) IN
             (SELECT workspace_id, upload_id FROM yichen_server.pixel_room_world_uploads
              WHERE workspace_id = $1 AND expires_at_unix_ms <= $2 LIMIT 16)",
            &[&context.workspace_id, &to_i64(request.updated_at_unix_ms)?],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
        let mode = mode_name(request.mode);
        if request.part_index == 0 {
            let open: i64 = tx.query_one("SELECT count(*) FROM yichen_server.pixel_room_world_uploads WHERE workspace_id = $1 AND owner_member_id = $2", &[&context.workspace_id, &context.member_id]).map_err(|_| ServerPixelRoomError::database())?.get(0);
            if open >= 2 {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::AssetQuotaExceeded,
                ));
            }
            tx.execute(
                "INSERT INTO yichen_server.pixel_room_world_uploads
                 (workspace_id, owner_member_id, upload_id, mode, expected_revision, part_count,
                  total_byte_length, expires_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
                &[
                    &context.workspace_id,
                    &context.member_id,
                    &request.upload_id,
                    &mode,
                    &to_i64(request.expected_revision)?,
                    &(i32::from(request.part_count)),
                    &(request.total_byte_length as i32),
                    &to_i64(
                        request
                            .updated_at_unix_ms
                            .saturating_add(WORLD_UPLOAD_TTL_MS),
                    )?,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?;
        }
        let row = tx
            .query_opt(
                "SELECT mode, expected_revision, part_count, received_parts, total_byte_length,
                    received_byte_length, expires_at_unix_ms
             FROM yichen_server.pixel_room_world_uploads
             WHERE workspace_id=$1 AND upload_id=$2 AND owner_member_id=$3 FOR UPDATE",
                &[
                    &context.workspace_id,
                    &request.upload_id,
                    &context.member_id,
                ],
            )
            .map_err(|_| ServerPixelRoomError::database())?
            .ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::UploadExpired))?;
        let received_parts: i32 = row.get(3);
        let received_bytes: i32 = row.get(5);
        if row.get::<_, String>(0) != mode
            || from_i64(row.get(1))? != request.expected_revision
            || row.get::<_, i32>(2) != i32::from(request.part_count)
            || received_parts != i32::from(request.part_index)
            || row.get::<_, i32>(4) != request.total_byte_length as i32
            || from_i64(row.get(6))? <= request.updated_at_unix_ms
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::UploadOffsetConflict,
            ));
        }
        let next_bytes = received_bytes
            .checked_add(request.fragment.len() as i32)
            .ok_or_else(ServerPixelRoomError::invalid)?;
        if next_bytes > request.total_byte_length as i32 {
            return Err(ServerPixelRoomError::invalid());
        }
        tx.execute("INSERT INTO yichen_server.pixel_room_world_upload_parts (workspace_id,upload_id,part_index,fragment) VALUES ($1,$2,$3,$4)", &[&context.workspace_id, &request.upload_id, &i32::from(request.part_index), &request.fragment]).map_err(|_| ServerPixelRoomError::database())?;
        let complete = request.part_index + 1 == request.part_count;
        let mut revision = request.expected_revision;
        let mut changed = false;
        if complete {
            if next_bytes != request.total_byte_length as i32 {
                return Err(ServerPixelRoomError::invalid());
            }
            let pieces = tx.query("SELECT fragment FROM yichen_server.pixel_room_world_upload_parts WHERE workspace_id=$1 AND upload_id=$2 ORDER BY part_index", &[&context.workspace_id, &request.upload_id]).map_err(|_| ServerPixelRoomError::database())?;
            let mut encoded = String::with_capacity(request.total_byte_length as usize);
            for piece in pieces {
                encoded.push_str(piece.get::<_, String>(0).as_str());
            }
            let mut candidate: Value =
                serde_json::from_str(&encoded).map_err(|_| ServerPixelRoomError::invalid())?;
            validate_world(
                &candidate,
                request.mode == ServerPixelRoomWorldSaveMode::Publish,
            )?;
            let scope = if request.mode == ServerPixelRoomWorldSaveMode::Draft {
                format!("draft:{}", context.member_id)
            } else {
                "published".to_owned()
            };
            lock_world_scope(&mut tx, &context.workspace_id, &scope)?;
            let (current, current_revision) = load_world(&mut tx, &context, &scope)?;
            if current_revision != request.expected_revision {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::RevisionConflict,
                ));
            }
            if request.mode == ServerPixelRoomWorldSaveMode::Publish {
                merge_published_shared_fields(&current, &mut candidate, &context.member_id)?;
            }
            authorize_world_change(&current, &mut candidate, &context, request.mode)?;
            candidate["revision"] = json!(current_revision);
            if candidate != current {
                changed = true;
                revision = current_revision
                    .checked_add(1)
                    .ok_or_else(ServerPixelRoomError::corrupt)?;
                candidate["revision"] = json!(revision);
                let refs = collect_world_asset_refs(&candidate)?;
                validate_world_assets(&mut tx, &context, &current, &refs)?;
                let encoded = serde_json::to_string(&candidate)
                    .map_err(|_| ServerPixelRoomError::invalid())?;
                if encoded.len() > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES {
                    return Err(ServerPixelRoomError::new(
                        ServerPixelRoomErrorKind::AssetQuotaExceeded,
                    ));
                }
                tx.execute(
                    "INSERT INTO yichen_server.pixel_room_world_documents (workspace_id,scope_key,revision,world_json,updated_by_member_id,updated_at_unix_ms)
                     VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (workspace_id,scope_key) DO UPDATE SET revision=EXCLUDED.revision,
                     world_json=EXCLUDED.world_json,updated_by_member_id=EXCLUDED.updated_by_member_id,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
                    &[&context.workspace_id, &scope, &to_i64(revision)?, &encoded, &context.member_id, &to_i64(request.updated_at_unix_ms)?],
                ).map_err(|_| ServerPixelRoomError::database())?;
                tx.execute("DELETE FROM yichen_server.pixel_room_world_asset_refs WHERE workspace_id=$1 AND scope_key=$2", &[&context.workspace_id, &scope]).map_err(|_| ServerPixelRoomError::database())?;
                for asset in refs {
                    tx.execute("INSERT INTO yichen_server.pixel_room_world_asset_refs (workspace_id,scope_key,asset_id) VALUES ($1,$2,$3)", &[&context.workspace_id, &scope, &asset]).map_err(|_| ServerPixelRoomError::database())?;
                }
            }
            tx.execute("DELETE FROM yichen_server.pixel_room_world_uploads WHERE workspace_id=$1 AND upload_id=$2", &[&context.workspace_id, &request.upload_id]).map_err(|_| ServerPixelRoomError::database())?;
        } else {
            tx.execute("UPDATE yichen_server.pixel_room_world_uploads SET received_parts=$3,received_byte_length=$4 WHERE workspace_id=$1 AND upload_id=$2", &[&context.workspace_id, &request.upload_id, &(received_parts + 1), &next_bytes]).map_err(|_| ServerPixelRoomError::database())?;
        }
        let result = ServerPixelRoomWorldWriteProgress {
            upload_id: request.upload_id.clone(),
            received_parts: request.part_index + 1,
            committed: complete,
            changed,
            revision,
        };
        finish_replay(
            &mut tx,
            &context,
            idempotency,
            &result,
            request.updated_at_unix_ms,
            replay_expires_at_unix_ms,
        )?;
        tx.commit().map_err(|_| ServerPixelRoomError::database())?;
        Ok((result, IdempotencyResultOrigin::Executed))
    }
}

fn mode_name(mode: ServerPixelRoomWorldSaveMode) -> &'static str {
    match mode {
        ServerPixelRoomWorldSaveMode::Draft => "draft",
        ServerPixelRoomWorldSaveMode::Publish => "publish",
        ServerPixelRoomWorldSaveMode::Shared => "shared",
    }
}
pub(super) fn ensure_legacy_write_allowed(client: &mut impl GenericClient, workspace_id: &str, structure: bool) -> Result<(), ServerPixelRoomError> {
    lock_world_scope(client, workspace_id, "published")?;
    if client.query_opt("SELECT 1 FROM yichen_server.pixel_room_world_documents WHERE workspace_id=$1 AND scope_key='published'", &[&workspace_id]).map_err(|_| ServerPixelRoomError::database())?.is_some() {
        return Err(ServerPixelRoomError::new(if structure { ServerPixelRoomErrorKind::StructureForbidden } else { ServerPixelRoomErrorKind::ContentForbidden }));
    }
    Ok(())
}
fn actor_kind_name(kind: ServerPixelRoomWorldActorKind) -> &'static str {
    match kind { ServerPixelRoomWorldActorKind::Member => "member", ServerPixelRoomWorldActorKind::Beichen => "beichen" }
}
fn actor_id(kind: ServerPixelRoomWorldActorKind, member_id: &str) -> String {
    format!("{}:{member_id}", actor_kind_name(kind))
}
fn pose_name(pose: ServerPixelRoomWorldPose) -> &'static str {
    match pose { ServerPixelRoomWorldPose::Standing => "standing", ServerPixelRoomWorldPose::Walking => "walking", ServerPixelRoomWorldPose::Sitting => "sitting", ServerPixelRoomWorldPose::Lying => "lying" }
}
fn parse_pose(pose: &str) -> Result<ServerPixelRoomWorldPose, ServerPixelRoomError> {
    match pose { "standing" => Ok(ServerPixelRoomWorldPose::Standing), "walking" => Ok(ServerPixelRoomWorldPose::Walking), "sitting" => Ok(ServerPixelRoomWorldPose::Sitting), "lying" => Ok(ServerPixelRoomWorldPose::Lying), _ => Err(ServerPixelRoomError::corrupt()) }
}
fn direction_name(direction: ServerPixelRoomWorldDirection) -> &'static str {
    match direction {
        ServerPixelRoomWorldDirection::Down => "down",
        ServerPixelRoomWorldDirection::Left => "left",
        ServerPixelRoomWorldDirection::Up => "up",
        ServerPixelRoomWorldDirection::Right => "right",
    }
}
fn parse_direction(direction: &str) -> Result<ServerPixelRoomWorldDirection, ServerPixelRoomError> {
    match direction {
        "down" => Ok(ServerPixelRoomWorldDirection::Down),
        "left" => Ok(ServerPixelRoomWorldDirection::Left),
        "up" => Ok(ServerPixelRoomWorldDirection::Up),
        "right" => Ok(ServerPixelRoomWorldDirection::Right),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}
fn character_action_name(action: ServerPixelRoomWorldCharacterAction) -> &'static str {
    match action {
        ServerPixelRoomWorldCharacterAction::Idle => "idle",
        ServerPixelRoomWorldCharacterAction::Walk => "walk",
        ServerPixelRoomWorldCharacterAction::Sit => "sit",
        ServerPixelRoomWorldCharacterAction::Lie => "lie",
        ServerPixelRoomWorldCharacterAction::Work => "work",
        ServerPixelRoomWorldCharacterAction::WorkSeated => "work-seated",
        ServerPixelRoomWorldCharacterAction::Exercise => "exercise",
    }
}
fn parse_character_action(
    action: &str,
) -> Result<ServerPixelRoomWorldCharacterAction, ServerPixelRoomError> {
    match action {
        "idle" => Ok(ServerPixelRoomWorldCharacterAction::Idle),
        "walk" => Ok(ServerPixelRoomWorldCharacterAction::Walk),
        "sit" => Ok(ServerPixelRoomWorldCharacterAction::Sit),
        "lie" => Ok(ServerPixelRoomWorldCharacterAction::Lie),
        "work" => Ok(ServerPixelRoomWorldCharacterAction::Work),
        "work-seated" => Ok(ServerPixelRoomWorldCharacterAction::WorkSeated),
        "exercise" => Ok(ServerPixelRoomWorldCharacterAction::Exercise),
        _ => Err(ServerPixelRoomError::corrupt()),
    }
}
fn system_character_action(
    activity: ServerPixelRoomPresenceActivity,
) -> ServerPixelRoomWorldCharacterAction {
    match activity {
        ServerPixelRoomPresenceActivity::Idle => ServerPixelRoomWorldCharacterAction::Idle,
        ServerPixelRoomPresenceActivity::Moving => ServerPixelRoomWorldCharacterAction::Walk,
        ServerPixelRoomPresenceActivity::Status | ServerPixelRoomPresenceActivity::Furniture => {
            ServerPixelRoomWorldCharacterAction::Work
        }
    }
}
fn world_point(point: (usize, usize)) -> ServerPixelRoomWorldPoint {
    ServerPixelRoomWorldPoint { column: point.0 as u16, row: point.1 as u16 }
}
fn member_default_map<'a>(world: &'a Value, member_id: &str) -> Result<&'a Value, ServerPixelRoomError> {
    let maps = array(world, "maps", 1, 32)?;
    maps.iter().find(|map| map["ownership"]["kind"] == "personal" && map["ownership"]["ownerId"] == member_id)
        .or_else(|| maps.iter().find(|map| map["ownership"]["kind"] == "public"))
        .ok_or_else(ServerPixelRoomError::corrupt)
}
fn furniture_use_point(world: &Value, map: &Value, instance_id: &str, use_point_id: &str) -> Result<((usize, usize), usize), ServerPixelRoomError> {
    let instance = array(map, "furniture", 0, 256)?.iter().find(|instance| instance["id"] == instance_id).ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    let definition = definition_for(world, instance)?;
    let use_point = array(definition, "usePoints", 0, 16)?.iter().find(|point| point["id"] == use_point_id).ok_or_else(|| ServerPixelRoomError::new(ServerPixelRoomErrorKind::NotFound))?;
    let base = point(&instance["position"])?;
    if let Some(positions) = use_point.get("positions") {
        let direction = string(instance, "orientation")?;
        let normalized = positions
            .get(direction)
            .or_else(|| positions.get("down"))
            .ok_or_else(ServerPixelRoomError::invalid)?;
        validate_anchor(normalized)?;
        let (width, height, render_height) = furniture_layout(definition, instance)?;
        let projected = (
            base.0
                + (normalized["x"]
                    .as_f64()
                    .ok_or_else(ServerPixelRoomError::invalid)?
                    * width as f64)
                    .floor()
                    .clamp(0.0, (width - 1) as f64) as usize,
            base.1
                + (normalized["y"]
                    .as_f64()
                    .ok_or_else(ServerPixelRoomError::invalid)?
                    * render_height as f64
                    - (render_height - height) as f64)
                    .floor()
                    .clamp(0.0, (height - 1) as f64) as usize,
        );
        let mut cells = furniture_ground_cells(world, instance)?
            .into_iter()
            .filter(|cell| cell.blocked || cell.interactive)
            .collect::<Vec<_>>();
        cells.sort_by_key(|cell| {
            (
                cell.position.0.abs_diff(projected.0) + cell.position.1.abs_diff(projected.1),
                cell.position.1,
                cell.position.0,
            )
        });
        let position = cells
            .first()
            .ok_or_else(ServerPixelRoomError::invalid)?
            .position;
        if position.0 >= integer(map, "columns", 4, 64)? as usize
            || position.1 >= integer(map, "rows", 4, 64)? as usize
        {
            return Err(ServerPixelRoomError::invalid());
        }
        return Ok((position, integer(use_point, "capacity", 1, 16)? as usize));
    }
    let relative = validate_relative_point(&use_point["position"])?;
    let column = base.0 as i64 + relative.0;
    let row = base.1 as i64 + relative.1;
    if column < 0 || row < 0 || column >= integer(map, "columns", 4, 64)? as i64 || row >= integer(map, "rows", 4, 64)? as i64 { return Err(ServerPixelRoomError::invalid()); }
    Ok(((column as usize, row as usize), integer(use_point, "capacity", 1, 16)? as usize))
}

#[derive(Clone, Copy)]
struct GroundCell {
    position: (usize, usize),
    blocked: bool,
    interactive: bool,
}

fn furniture_layout(
    definition: &Value,
    instance: &Value,
) -> Result<(usize, usize, usize), ServerPixelRoomError> {
    let columns = integer(&definition["footprint"], "columns", 1, 16)? as usize;
    let rows = integer(&definition["footprint"], "rows", 1, 16)? as usize;
    let render_height = if definition.get("renderHeight").is_some() {
        integer(definition, "renderHeight", rows as u64, 32)? as usize
    } else {
        rows
    };
    let turned = matches!(
        allowed(instance, "orientation", DIRECTIONS)?,
        "left" | "right"
    );
    let height = if turned { columns } else { rows };
    Ok((
        if turned { rows } else { columns },
        height,
        height + render_height - rows,
    ))
}

fn furniture_ground_cells(
    world: &Value,
    instance: &Value,
) -> Result<Vec<GroundCell>, ServerPixelRoomError> {
    let definition = definition_for(world, instance)?;
    let columns = integer(&definition["footprint"], "columns", 1, 16)? as usize;
    let rows = integer(&definition["footprint"], "rows", 1, 16)? as usize;
    let base = point(&instance["position"])?;
    let direction = allowed(instance, "orientation", DIRECTIONS)?;
    let explicit = definition
        .get("cellRules")
        .map(|_| array(definition, "cellRules", 0, columns * rows))
        .transpose()?;
    let nonblocking_layer = matches!(definition["layer"].as_str(), Some("floor" | "wall"));
    let override_blocking = nullable_boolean(instance, "blockingOverride")?;
    let actions = if !nullable_field(instance, "actions")?.is_null() {
        array(instance, "actions", 0, 8)?
    } else {
        array(definition, "actions", 0, 8)?
    };
    let mut cells = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        for column in 0..columns {
            let rule = explicit.and_then(|cells| {
                cells.iter().find(|cell| {
                    cell["x"].as_u64() == Some(column as u64)
                        && cell["y"].as_u64() == Some(row as u64)
                })
            });
            let relative = match direction {
                "up" => (columns - 1 - column, rows - 1 - row),
                "left" => (rows - 1 - row, column),
                "right" => (row, columns - 1 - column),
                _ => (column, row),
            };
            cells.push(GroundCell {
                position: (base.0 + relative.0, base.1 + relative.1),
                blocked: !nonblocking_layer
                    && override_blocking.unwrap_or(if explicit.is_some() {
                        rule.is_some_and(|rule| rule["blocked"] == true)
                    } else {
                        boolean(definition, "blocking")?
                    }),
                interactive: if explicit.is_some() {
                    rule.is_some_and(|rule| rule["interactive"] == true)
                } else {
                    !actions.is_empty()
                },
            });
        }
    }
    Ok(cells)
}

fn neighboring_points(point: (usize, usize), columns: usize, rows: usize) -> Vec<(usize, usize)> {
    let mut result = Vec::with_capacity(4);
    if point.0 > 0 {
        result.push((point.0 - 1, point.1));
    }
    if point.0 + 1 < columns {
        result.push((point.0 + 1, point.1));
    }
    if point.1 > 0 {
        result.push((point.0, point.1 - 1));
    }
    if point.1 + 1 < rows {
        result.push((point.0, point.1 + 1));
    }
    result
}

fn connected_furniture_use_cells(
    world: &Value,
    map: &Value,
    instance: &Value,
    from: (usize, usize),
) -> Result<Vec<(usize, usize)>, ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    let wall_mounted = definition_for(world, instance)?["layer"] == "wall";
    let mut other_blocked = BTreeSet::new();
    for other in array(map, "furniture", 0, 256)? {
        if other["id"] != instance["id"] {
            other_blocked.extend(
                furniture_ground_cells(world, other)?
                    .into_iter()
                    .filter(|cell| cell.blocked)
                    .map(|cell| cell.position),
            );
        }
    }
    let mut cells = BTreeSet::new();
    for cell in furniture_ground_cells(world, instance)? {
        if cell.position.0 < columns
            && cell.position.1 < rows
            && (cell.blocked || cell.interactive)
            && !other_blocked.contains(&cell.position)
            && (wall_mounted || tile_walkable(world, map, cell.position)?)
        {
            cells.insert(cell.position);
        }
    }
    if !cells.contains(&from) {
        return Ok(Vec::new());
    }
    let mut seen = BTreeSet::from([from]);
    let mut result = vec![from];
    let mut index = 0;
    while index < result.len() {
        for neighbor in neighboring_points(result[index], columns, rows) {
            if cells.contains(&neighbor) && seen.insert(neighbor) {
                result.push(neighbor);
            }
        }
        index += 1;
    }
    Ok(result)
}
fn channel_scope(channel: ServerPixelRoomWorldChannel, member_id: &str) -> String {
    match channel {
        ServerPixelRoomWorldChannel::Draft => format!("draft:{member_id}"),
        ServerPixelRoomWorldChannel::Published => "published".to_owned(),
    }
}
fn lock_world_scope(
    client: &mut impl GenericClient,
    workspace_id: &str,
    scope: &str,
) -> Result<(), ServerPixelRoomError> {
    client
        .execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 90421122))",
            &[&format!("{workspace_id}:{scope}")],
        )
        .map_err(|_| ServerPixelRoomError::database())?;
    Ok(())
}
fn read_world_fragment(
    client: &mut impl GenericClient,
    workspace_id: &str,
    scope: &str,
    offset: u32,
    max_bytes: u32,
) -> Result<Option<Row>, ServerPixelRoomError> {
    client.query_opt("SELECT revision,octet_length(world_json),substring(convert_to(world_json,'UTF8') FROM $3 FOR $4),scope_key,world_json::jsonb->>'schemaVersion'
                      FROM yichen_server.pixel_room_world_documents WHERE workspace_id=$1 AND scope_key IN ($2,'published')
                      ORDER BY CASE WHEN scope_key=$2 THEN 0 ELSE 1 END LIMIT 1",
                      &[&workspace_id,&scope,&(offset as i32+1),&(max_bytes as i32)]).map_err(|_|ServerPixelRoomError::database())
}
fn load_world(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    scope: &str,
) -> Result<(Value, u64), ServerPixelRoomError> {
    let row = client.query_opt("SELECT world_json,revision FROM yichen_server.pixel_room_world_documents WHERE workspace_id=$1 AND scope_key=$2", &[&context.workspace_id, &scope]).map_err(|_| ServerPixelRoomError::database())?;
    if let Some(row) = row {
        let world = serde_json::from_str(row.get::<_, String>(0).as_str())
            .map_err(|_| ServerPixelRoomError::corrupt())?;
        require_world_version(&world)?;
        return Ok((world, from_i64(row.get(1))?));
    }
    if scope != "published" {
        let (mut world, _) = load_world(client, context, "published")?;
        world["revision"] = json!(0);
        return Ok((world, 0));
    }
    lock_world_scope(client, &context.workspace_id, "published")?;
    if let Some(row) = client.query_opt("SELECT world_json,revision FROM yichen_server.pixel_room_world_documents WHERE workspace_id=$1 AND scope_key='published'", &[&context.workspace_id]).map_err(|_| ServerPixelRoomError::database())? {
        let world = serde_json::from_str(row.get::<_,String>(0).as_str()).map_err(|_|ServerPixelRoomError::corrupt())?;
        require_world_version(&world)?;
        return Ok((world,from_i64(row.get(1))?));
    }
    let (world, revision) = bootstrap_world(client, context)?;
    let encoded = serde_json::to_string(&world).map_err(|_| ServerPixelRoomError::corrupt())?;
    client.execute("INSERT INTO yichen_server.pixel_room_world_documents (workspace_id,scope_key,revision,world_json,updated_by_member_id,updated_at_unix_ms) VALUES ($1,'published',0,$2,$3,1)", &[&context.workspace_id,&encoded,&context.member_id]).map_err(|_|ServerPixelRoomError::database())?;
    for asset in collect_world_asset_refs(&world)? {
        client.execute("INSERT INTO yichen_server.pixel_room_world_asset_refs (workspace_id,scope_key,asset_id) VALUES ($1,'published',$2)", &[&context.workspace_id,&asset]).map_err(|_|ServerPixelRoomError::database())?;
    }
    Ok((world, revision))
}

fn bootstrap_world(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
) -> Result<(Value, u64), ServerPixelRoomError> {
    static TEMPLATE: OnceLock<Value> = OnceLock::new();
    let template = TEMPLATE
        .get_or_init(|| serde_json::from_str(WORLD_TEMPLATE).expect("checked pixel room template"))
        .clone();
    let mut world = template.clone();
    let owner_id = format!("server:{}", context.workspace_id);
    world["ownerId"] = json!(owner_id);
    world["id"] = json!("server-room");
    world["name"] = json!("共享像素房间");
    let mut home = world["maps"][0].clone();
    home["ownership"] = json!({"kind":"public"});
    home["portals"] = json!(array(&home, "portals", 0, 64)?.iter().filter(|portal| portal["targetMapId"] == "yard").cloned().collect::<Vec<_>>());
    let entry = nearest_walkable(&world, &home, point(&home["entry"])?)?;
    home["entry"] = json!({"column":entry.0,"row":entry.1});
    let mut yard = world["maps"][1].clone();
    yard["ownership"] = json!({"kind":"public"});
    yard["portals"] = json!(array(&yard, "portals", 0, 64)?.iter().filter(|portal| portal["targetMapId"] == "home").cloned().collect::<Vec<_>>());
    let members = client.query("SELECT member_id,display_name FROM yichen_server.members WHERE workspace_id=$1 AND status='active' ORDER BY member_id LIMIT 31", &[&context.workspace_id]).map_err(|_| ServerPixelRoomError::database())?;
    if members.len() > 30 {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::AssetQuotaExceeded,
        ));
    }
    let mut maps = vec![home, yard];
    let mut avatars = Vec::new();
    for member in &members {
        let member_id: String = member.get(0);
        let display_name: String = member.get(1);
        let private = private_map_for_member(&template, &world, &member_id, &display_name)?;
        maps.push(private);
        let mut avatar = template["avatars"][0].clone();
        avatar["id"] = json!(format!("member:{member_id}"));
        avatar["ownerId"] = json!(member_id);
        avatar["name"] = json!(display_name);
        avatars.push(avatar);
        let mut local_beichen = template["avatars"][1].clone();
        local_beichen["id"] = json!(format!("beichen:{member_id}"));
        local_beichen["ownerId"] = json!(member_id);
        local_beichen["name"] = json!(format!("北辰 · {}", display_name.chars().take(120).collect::<String>()));
        avatars.push(local_beichen);
    }
    let mut beichen = template["avatars"][1].clone();
    beichen["id"] = json!("beichen:server");
    beichen["ownerId"] = json!(owner_id);
    beichen["name"] = json!("北辰 · 服务器");
    avatars.push(beichen);
    world["maps"] = json!(maps);
    world["avatars"] = json!(avatars);
    world["revision"] = json!(0);
    validate_world(&world, false).map_err(|_| ServerPixelRoomError::corrupt())?;
    Ok((world, 0))
}

fn private_map_for_member(
    template: &Value,
    definitions: &Value,
    member_id: &str,
    display_name: &str,
) -> Result<Value, ServerPixelRoomError> {
    let maps = array(template, "maps", 1, 32)?;
    let mut private = maps
        .iter()
        .find(|map| map["id"] == "owner-room")
        .unwrap_or(&maps[0])
        .clone();
    private["id"] = json!(format!("house:{member_id}"));
    private["name"] = json!(format!(
        "{}的小屋",
        display_name.chars().take(50).collect::<String>()
    ));
    private["ownership"] = json!({"kind":"personal","ownerId":member_id});
    private["portals"] = json!([]);
    let entry = nearest_walkable(definitions, &private, point(&private["entry"])?)?;
    private["entry"] = json!({"column":entry.0,"row":entry.1});
    Ok(private)
}

fn ensure_member_rooms(
    client: &mut impl GenericClient,
    context: &PixelRoomMemberContext,
    now: u64,
) -> Result<(), ServerPixelRoomError> {
    let missing = client.query("WITH room_owners AS MATERIALIZED (SELECT room->'ownership'->>'ownerId' AS owner_id FROM yichen_server.pixel_room_world_documents d CROSS JOIN LATERAL jsonb_array_elements(d.world_json::jsonb->'maps') room WHERE d.workspace_id=$1 AND d.scope_key='published' AND room->'ownership'->>'kind'='personal') SELECT m.member_id,m.display_name FROM yichen_server.members m WHERE m.workspace_id=$1 AND m.status='active' AND NOT EXISTS (SELECT 1 FROM room_owners WHERE owner_id=m.member_id) ORDER BY m.member_id LIMIT 31", &[&context.workspace_id]).map_err(|_| ServerPixelRoomError::database())?;
    if missing.is_empty() { return Ok(()); }
    lock_world_scope(client, &context.workspace_id, "published")?;
    let (mut world, revision) = load_world(client, context, "published")?;
    let mut changed = false;
    for member in missing {
        let member_id: String = member.get(0);
        if array(&world, "maps", 1, 32)?.iter().any(|map| map["ownership"]["kind"] == "personal" && map["ownership"]["ownerId"] == member_id) { continue; }
        if array(&world, "maps", 1, 32)?.len() >= 32 { return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetQuotaExceeded)); }
        let display_name: String = member.get(1);
        let template: Value =
            serde_json::from_str(WORLD_TEMPLATE).map_err(|_| ServerPixelRoomError::corrupt())?;
        for field in ["tileDefinitions", "furnitureDefinitions"] {
            for definition in array(&template, field, 0, 256)? {
                let definitions = world[field].as_array_mut().ok_or_else(ServerPixelRoomError::corrupt)?;
                if !definitions.iter().any(|existing| existing["id"] == definition["id"] && existing["version"] == definition["version"]) { definitions.push(definition.clone()); }
            }
        }
        let private = private_map_for_member(&template, &world, &member_id, &display_name)?;
        world["maps"].as_array_mut().ok_or_else(ServerPixelRoomError::corrupt)?.push(private);
        for (index, kind) in [ServerPixelRoomWorldActorKind::Member, ServerPixelRoomWorldActorKind::Beichen].into_iter().enumerate() {
            let mut avatar = template["avatars"][index].clone();
            avatar["id"] = json!(actor_id(kind, &member_id));
            avatar["ownerId"] = json!(member_id);
            avatar["name"] = json!(if kind == ServerPixelRoomWorldActorKind::Member { display_name.clone() } else { format!("北辰 · {}", display_name.chars().take(120).collect::<String>()) });
            if !array(&world, "avatars", 1, 64)?.iter().any(|current| current["id"] == avatar["id"]) { world["avatars"].as_array_mut().ok_or_else(ServerPixelRoomError::corrupt)?.push(avatar); }
        }
        changed = true;
    }
    if changed {
        world["revision"] = json!(revision.checked_add(1).ok_or_else(ServerPixelRoomError::corrupt)?);
        validate_world(&world, false).map_err(|_| ServerPixelRoomError::corrupt())?;
        store_world_record(client, context, "published", &world, now)?;
    }
    Ok(())
}
fn store_world_record(client: &mut impl GenericClient, context: &PixelRoomMemberContext, scope: &str, world: &Value, now: u64) -> Result<(), ServerPixelRoomError> {
    let encoded = serde_json::to_string(world).map_err(|_| ServerPixelRoomError::invalid())?;
    if encoded.len() > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES { return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::AssetQuotaExceeded)); }
    let revision = integer(world, "revision", 0, i64::MAX as u64)?;
    client.execute("INSERT INTO yichen_server.pixel_room_world_documents (workspace_id,scope_key,revision,world_json,updated_by_member_id,updated_at_unix_ms) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (workspace_id,scope_key) DO UPDATE SET revision=EXCLUDED.revision,world_json=EXCLUDED.world_json,updated_by_member_id=EXCLUDED.updated_by_member_id,updated_at_unix_ms=EXCLUDED.updated_at_unix_ms", &[&context.workspace_id, &scope, &to_i64(revision)?, &encoded, &context.member_id, &to_i64(now)?]).map_err(|_| ServerPixelRoomError::database())?;
    client.execute("DELETE FROM yichen_server.pixel_room_world_asset_refs WHERE workspace_id=$1 AND scope_key=$2", &[&context.workspace_id, &scope]).map_err(|_| ServerPixelRoomError::database())?;
    for asset in collect_world_asset_refs(world)? { client.execute("INSERT INTO yichen_server.pixel_room_world_asset_refs (workspace_id,scope_key,asset_id) VALUES ($1,$2,$3)", &[&context.workspace_id, &scope, &asset]).map_err(|_| ServerPixelRoomError::database())?; }
    Ok(())
}

fn authorize_world_change(
    current: &Value,
    candidate: &mut Value,
    context: &PixelRoomMemberContext,
    mode: ServerPixelRoomWorldSaveMode,
) -> Result<(), ServerPixelRoomError> {
    if mode == ServerPixelRoomWorldSaveMode::Shared {
        validate_shared_world_structure(current, candidate)?;
    }
    if mode == ServerPixelRoomWorldSaveMode::Publish
        && !array(candidate, "maps", 1, 32)?
            .iter()
            .any(|map| map["ownership"]["kind"] == "public")
    {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::StructureForbidden,
        ));
    }
    if candidate["ownerId"] != current["ownerId"] || candidate["id"] != current["id"] {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::StructureForbidden,
        ));
    }
    let core = context.is_local_owner;
    if !core
        && ["name", "stylePackId"]
            .iter()
            .any(|key| candidate[*key] != current[*key])
    {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::StructureForbidden,
        ));
    }
    let old_maps = keyed(current, "maps")?;
    let new_maps = keyed(candidate, "maps")?;
    for (id, old) in &old_maps {
        if !new_maps.contains_key(id) && !editable_map(old, context) {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::StructureForbidden,
            ));
        }
    }
    for (id, map) in &new_maps {
        let old = old_maps.get(id);
        if let Some(old) = old {
            if map["ownership"] != old["ownership"] {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::StructureForbidden,
                ));
            }
            if map_structure(map) != map_structure(old)
                && (mode == ServerPixelRoomWorldSaveMode::Shared || !editable_map(old, context))
            {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::StructureForbidden,
                ));
            }
            authorize_content(old, map, context)?;
        } else {
            if mode == ServerPixelRoomWorldSaveMode::Shared || !editable_map(map, context) {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::StructureForbidden,
                ));
            }
            authorize_content(&json!({"furniture":[]}), map, context)?;
        }
    }
    for field in ["tileDefinitions", "furnitureDefinitions"] {
        if candidate[field] == current[field] {
            continue;
        }
        if mode == ServerPixelRoomWorldSaveMode::Shared {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::StructureForbidden,
            ));
        }
        let old_defs = definitions_keyed(current, field)?;
        let new_defs = definitions_keyed(candidate, field)?;
        for key in old_defs.keys().chain(new_defs.keys()) {
            if old_defs.get(key) == new_defs.get(key) {
                continue;
            }
            for map in old_maps.values().chain(new_maps.values()) {
                if map_references_definition(map, field, key) && !editable_map(map, context) {
                    return Err(ServerPixelRoomError::new(
                        ServerPixelRoomErrorKind::StructureForbidden,
                    ));
                }
            }
        }
    }
    let old_avatars = keyed(current, "avatars")?;
    let new_avatars = keyed(candidate, "avatars")?;
    for id in old_avatars.keys().chain(new_avatars.keys()) {
        if old_avatars.get(id) == new_avatars.get(id) {
            continue;
        }
        let old = old_avatars.get(id);
        let new = new_avatars.get(id);
        if old.is_some_and(|avatar| avatar["ownerId"] != context.member_id)
            || new.is_some_and(|avatar| avatar["ownerId"] != context.member_id)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::StructureForbidden,
            ));
        }
    }
    let old_characters = optional_keyed(current, "characterDefinitions", 256)?;
    let new_characters = optional_keyed(candidate, "characterDefinitions", 256)?;
    for id in old_characters.keys().chain(new_characters.keys()) {
        if old_characters.get(id) == new_characters.get(id) {
            continue;
        }
        if old_characters
            .get(id)
            .is_some_and(|character| character["ownerId"] != context.member_id)
            || new_characters
                .get(id)
                .is_some_and(|character| character["ownerId"] != context.member_id)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::StructureForbidden,
            ));
        }
    }
    for map in candidate["maps"]
        .as_array_mut()
        .ok_or_else(ServerPixelRoomError::invalid)?
    {
        for instance in map["furniture"]
            .as_array_mut()
            .ok_or_else(ServerPixelRoomError::invalid)?
        {
            for entry in instance["content"]
                .as_array_mut()
                .ok_or_else(ServerPixelRoomError::invalid)?
            {
                if entry["authorId"] == context.member_id {
                    entry["authorName"] = json!(context.display_name);
                }
            }
            if instance["switchedBy"]["memberId"] == context.member_id {
                instance["switchedBy"]["displayName"] = json!(context.display_name);
            }
        }
    }
    Ok(())
}

pub(super) fn merge_published_shared_fields(current: &Value, candidate: &mut Value, editing_owner: &str) -> Result<(), ServerPixelRoomError> {
    let current_maps = keyed(current, "maps")?;
    for map in candidate["maps"].as_array_mut().ok_or_else(ServerPixelRoomError::invalid)? {
        let Some(previous) = current_maps.get(identifier(map, "id")?) else { continue; };
        let previous_instances = keyed(previous, "furniture")?;
        for instance in map["furniture"].as_array_mut().ok_or_else(ServerPixelRoomError::invalid)? {
            if let Some(previous) = previous_instances.get(identifier(instance, "id")?) {
                for field in ["content", "currentContentId", "switchedBy"] { instance[field] = previous[field].clone(); }
            }
        }
    }
    let avatars = candidate["avatars"].as_array_mut().ok_or_else(ServerPixelRoomError::invalid)?;
    for avatar in array(current, "avatars", 1, 64)? {
        if avatar["ownerId"] == editing_owner { continue; }
        if let Some(candidate) = avatars.iter_mut().find(|candidate| candidate["id"] == avatar["id"]) { *candidate = avatar.clone(); }
        else { avatars.push(avatar.clone()); }
    }
    if avatars.len() > 64 { return Err(ServerPixelRoomError::invalid()); }
    for character in optional_array(current, "characterDefinitions", 256)? {
        if character["ownerId"] == editing_owner {
            continue;
        }
        if candidate.get("characterDefinitions").is_none() {
            candidate["characterDefinitions"] = json!([]);
        }
        let characters = candidate["characterDefinitions"]
            .as_array_mut()
            .ok_or_else(ServerPixelRoomError::invalid)?;
        if let Some(candidate) = characters
            .iter_mut()
            .find(|candidate| candidate["id"] == character["id"])
        {
            *candidate = character.clone();
        } else {
            characters.push(character.clone());
        }
        if characters.len() > 256 {
            return Err(ServerPixelRoomError::invalid());
        }
    }
    Ok(())
}

fn authorize_content(
    old_map: &Value,
    new_map: &Value,
    context: &PixelRoomMemberContext,
) -> Result<(), ServerPixelRoomError> {
    let old = keyed(old_map, "furniture")?;
    let new = keyed(new_map, "furniture")?;
    for (id, previous) in &old {
        if !new.contains_key(id)
            && array(previous, "content", 0, 4096)?
                .iter()
                .any(|entry| entry["authorId"] != context.member_id)
            && !context.is_local_owner
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::ContentForbidden,
            ));
        }
    }
    for (id, instance) in new {
        let old_instance = old.get(&id);
        let old_entries = old_instance
            .map(|entry| keyed(entry, "content"))
            .transpose()?
            .unwrap_or_default();
        let new_entries = keyed(instance, "content")?;
        if new_entries.len() > 100 && new_entries.keys().any(|id| !old_entries.contains_key(id)) {
            return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::ContentForbidden));
        }
        for (entry_id, entry) in &new_entries {
            if old_entries.get(entry_id) == Some(entry) {
                continue;
            }
            if entry["authorId"] != context.member_id
                || old_entries
                    .get(entry_id)
                    .is_some_and(|previous| previous["authorId"] != context.member_id)
                || content_text_chars(&entry["content"]) > 4096
            {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::ContentForbidden,
                ));
            }
        }
        for (entry_id, entry) in &old_entries {
            if !new_entries.contains_key(entry_id)
                && entry["authorId"] != context.member_id
                && !context.is_local_owner
            {
                return Err(ServerPixelRoomError::new(
                    ServerPixelRoomErrorKind::ContentForbidden,
                ));
            }
        }
        if old_instance.is_some_and(|previous| previous["switchedBy"] != instance["switchedBy"])
            && !instance["switchedBy"].is_null()
            && instance["switchedBy"]["memberId"] != context.member_id
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::ContentForbidden,
            ));
        }
        if old_instance
            .is_some_and(|previous| previous["currentContentId"] != instance["currentContentId"])
            && !instance["currentContentId"].is_null()
            && instance["switchedBy"]["memberId"] != context.member_id
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::ContentForbidden,
            ));
        }
    }
    Ok(())
}

fn editable_map(map: &Value, context: &PixelRoomMemberContext) -> bool {
    match map["ownership"]["kind"].as_str() {
        Some("public") => context.is_local_owner,
        Some("personal") => context.is_local_owner || map["ownership"]["ownerId"] == context.member_id,
        _ => false,
    }
}
fn map_structure(map: &Value) -> Value {
    let mut value = map.clone();
    if let Some(furniture) = value["furniture"].as_array_mut() {
        for instance in furniture {
            if let Some(instance) = instance.as_object_mut() {
                for key in ["content", "currentContentId", "switchedBy"] {
                    instance.remove(key);
                }
            }
        }
    }
    value
}
pub(super) fn validate_shared_world_structure(current: &Value, candidate: &Value) -> Result<(), ServerPixelRoomError> {
    let mut before = current.clone();
    let mut after = candidate.clone();
    for document in [&mut before, &mut after] {
        let fields = document
            .as_object_mut()
            .ok_or_else(ServerPixelRoomError::invalid)?;
        for key in ["revision", "maps", "avatars", "characterDefinitions"] {
            fields.remove(key);
        }
    }
    if before != after {
        return Err(ServerPixelRoomError::new(
            ServerPixelRoomErrorKind::StructureForbidden,
        ));
    }
    let old_maps = keyed(current, "maps")?;
    let new_maps = keyed(candidate, "maps")?;
    if old_maps.len() != new_maps.len() || old_maps.iter().any(|(id, before)| new_maps.get(id).is_none_or(|after| map_structure(before) != map_structure(after))) {
        return Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::StructureForbidden));
    }
    Ok(())
}
fn keyed<'a>(
    value: &'a Value,
    field: &str,
) -> Result<BTreeMap<String, &'a Value>, ServerPixelRoomError> {
    Ok(array(value, field, 0, 4096)?
        .iter()
        .map(|entry| Ok((string(entry, "id")?.to_owned(), entry)))
        .collect::<Result<BTreeMap<_, _>, ServerPixelRoomError>>()?)
}
fn optional_keyed<'a>(
    value: &'a Value,
    field: &str,
    max: usize,
) -> Result<BTreeMap<String, &'a Value>, ServerPixelRoomError> {
    optional_array(value, field, max)?
        .iter()
        .map(|entry| Ok((identifier(entry, "id")?.to_owned(), entry)))
        .collect()
}
fn definitions_keyed<'a>(
    value: &'a Value,
    field: &str,
) -> Result<BTreeMap<String, &'a Value>, ServerPixelRoomError> {
    Ok(array(value, field, 0, 256)?
        .iter()
        .map(|entry| {
            Ok((
                format!(
                    "{}:{}",
                    string(entry, "id")?,
                    integer(entry, "version", 1, u32::MAX as u64)?
                ),
                entry,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, ServerPixelRoomError>>()?)
}
fn map_references_definition(map: &Value, field: &str, key: &str) -> bool {
    if field == "tileDefinitions" {
        map["tiles"].as_array().is_some_and(|tiles| {
            tiles.iter().any(|tile| {
                format!("{}:1", tile["definitionId"].as_str().unwrap_or_default()) == key
            })
        })
    } else {
        map["furniture"].as_array().is_some_and(|instances| {
            instances.iter().any(|instance| {
                format!(
                    "{}:{}",
                    instance["definitionId"].as_str().unwrap_or_default(),
                    instance["definitionVersion"].as_u64().unwrap_or_default()
                ) == key
            })
        })
    }
}
fn validate_world_assets(
    tx: &mut Transaction<'_>,
    context: &PixelRoomMemberContext,
    current: &Value,
    refs: &BTreeSet<String>,
) -> Result<(), ServerPixelRoomError> {
    let existing = collect_world_asset_refs(current)?;
    for asset in refs {
        lock_asset_scope(tx, &context.workspace_id, asset)?;
        let metadata = load_asset_metadata(tx, &context.workspace_id, asset)?;
        if metadata.state != ServerPixelRoomAssetState::Ready
            || (!existing.contains(asset)
                && metadata.owner_member_id != context.member_id
                && !context.is_local_owner)
        {
            return Err(ServerPixelRoomError::new(
                ServerPixelRoomErrorKind::AssetForbidden,
            ));
        }
    }
    Ok(())
}
pub(super) fn collect_world_asset_refs(value: &Value) -> Result<BTreeSet<String>, ServerPixelRoomError> {
    fn visit(value: &Value, refs: &mut BTreeSet<String>) -> Result<(), ServerPixelRoomError> {
        match value {
            Value::Array(values) => {
                for value in values {
                    visit(value, refs)?;
                }
            }
            Value::Object(values) => {
                if let Some(asset) = values.get("assetRef") {
                    let asset = asset
                        .as_str()
                        .filter(|asset| {
                            asset.len() == 32
                                && asset.bytes().all(|byte| {
                                    byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()
                                })
                        })
                        .ok_or_else(ServerPixelRoomError::invalid)?;
                    refs.insert(asset.to_owned());
                }
                for value in values.values() {
                    visit(value, refs)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut refs = BTreeSet::new();
    visit(value, &mut refs)?;
    Ok(refs)
}

fn require_world_schema(version: Option<u64>) -> Result<(), ServerPixelRoomError> {
    match version {
        Some(3) => Ok(()),
        Some(version) if version > 3 => Err(ServerPixelRoomError::new(ServerPixelRoomErrorKind::FutureVersion)),
        _ => Err(ServerPixelRoomError::invalid()),
    }
}

fn require_world_version(world: &Value) -> Result<(), ServerPixelRoomError> {
    require_world_schema(world["schemaVersion"].as_u64())
}

pub(super) fn validate_world(world: &Value, publish: bool) -> Result<(), ServerPixelRoomError> {
    require_world_version(world)?;
    identifier(world, "id")?;
    visible(world, "ownerId", 256)?;
    visible(world, "name", 64)?;
    identifier(world, "stylePackId")?;
    integer(world, "revision", 0, i64::MAX as u64)?;
    let tiles = array(world, "tileDefinitions", 1, 256)?;
    let furniture = array(world, "furnitureDefinitions", 0, 256)?;
    let avatars = array(world, "avatars", 1, 64)?;
    let maps = array(world, "maps", 1, 32)?;
    let characters = optional_array(world, "characterDefinitions", 256)?;
    unique_ids(tiles)?;
    unique_ids(avatars)?;
    unique_ids(maps)?;
    unique_ids(characters)?;
    let mut versions = BTreeSet::new();
    for definition in tiles {
        identifier(definition, "id")?;
        integer(definition, "version", 1, u32::MAX as u64)?;
        visible(definition, "name", 64)?;
        boolean(definition, "walkable")?;
        allowed(definition, "layer", &["ground", "wall", "overlay"])?;
        validate_image(&definition["image"])?;
        validate_animations(&definition["animations"])?;
    }
    for definition in furniture {
        let id = identifier(definition, "id")?;
        let version = integer(definition, "version", 1, u32::MAX as u64)?;
        if !versions.insert((id, version)) {
            return Err(ServerPixelRoomError::invalid());
        }
        visible(definition, "name", 64)?;
        visible(definition, "category", 64)?;
        integer(&definition["footprint"], "columns", 1, 16)?;
        integer(&definition["footprint"], "rows", 1, 16)?;
        boolean(definition, "blocking")?;
        validate_anchor(&definition["anchor"])?;
        validate_image(&definition["image"])?;
        validate_animations(&definition["animations"])?;
        let orientations = array(definition, "supportedOrientations", 1, 4)?;
        validate_furniture_presentation(definition)?;
        let orientation_images = definition["orientationImages"]
            .as_object()
            .ok_or_else(ServerPixelRoomError::invalid)?;
        if orientation_images.len() > 4 {
            return Err(ServerPixelRoomError::invalid());
        }
        for (direction, image) in orientation_images {
            if !DIRECTIONS.contains(&direction.as_str()) {
                return Err(ServerPixelRoomError::invalid());
            }
            validate_image(image)?;
        }
        for orientation in orientations {
            let orientation = orientation
                .as_str()
                .filter(|value| ["down", "left", "up", "right"].contains(value))
                .ok_or_else(ServerPixelRoomError::invalid)?;
            if orientation != "down" && !orientation_images.contains_key(orientation) {
                return Err(ServerPixelRoomError::invalid());
            }
        }
        let points = array(definition, "usePoints", 0, 16)?;
        unique_ids(points)?;
        for point in points {
            identifier(point, "id")?;
            validate_relative_point(&point["position"])?;
            validate_relative_point(&point["approach"])?;
            allowed(point, "direction", &["down", "left", "up", "right"])?;
            allowed(point, "pose", &["standing", "walking", "sitting", "lying"])?;
            integer(point, "capacity", 1, 16)?;
            if point.get("label").is_some() {
                visible(point, "label", 64)?;
            }
            if let Some(positions) = point.get("positions") {
                validate_direction_points(positions, true)?;
            }
        }
        validate_actions(&definition["actions"], definition)?;
        if definition.get("defaultAnimationActionId").is_some() {
            validate_animation_action_reference(
                definition,
                identifier(definition, "defaultAnimationActionId")?,
            )?;
        }
        if let Some(ids) = definition["light"].get("activeActionIds") {
            for id in string_ids(ids, 8)? {
                validate_animation_action_reference(definition, id)?;
            }
        }
    }
    for avatar in avatars {
        identifier(avatar, "id")?;
        visible(avatar, "ownerId", 256)?;
        visible(avatar, "name", 128)?;
        validate_anchor(&avatar["anchor"])?;
        validate_anchor(&avatar["headAnchor"])?;
        validate_image(&avatar["image"])?;
        validate_character_presentation(avatar)?;
        if avatar.get("characterId").is_some() {
            identifier(avatar, "characterId")?;
        }
        let poses = avatar["poses"]
            .as_object()
            .ok_or_else(ServerPixelRoomError::invalid)?;
        for (pose, entry) in poses {
            if !["standing", "walking", "sitting", "lying"].contains(&pose.as_str()) {
                return Err(ServerPixelRoomError::invalid());
            }
            if !nullable_field(entry, "image")?.is_null() {
                validate_image(&entry["image"])?;
            }
            if !nullable_field(entry, "animation")?.is_null() {
                validate_animation(&entry["animation"])?;
            }
        }
    }
    for character in characters {
        identifier(character, "id")?;
        visible(character, "ownerId", 256)?;
        visible(character, "name", 128)?;
        validate_image(&character["image"])?;
        validate_character_presentation(character)?;
    }
    for map in maps {
        identifier(map, "id")?;
        visible(map, "name", 64)?;
        let ownership = allowed(&map["ownership"], "kind", &["personal", "public"])?;
        if ownership == "personal" {
            visible(&map["ownership"], "ownerId", 256)?;
        }
        let columns = integer(map, "columns", 4, 64)? as usize;
        let rows = integer(map, "rows", 4, 64)? as usize;
        if map.get("outdoor").is_some() {
            boolean(map, "outdoor")?;
        }
        if map.get("wallHeight").is_some() {
            integer(map, "wallHeight", 2, 8)?;
        }
        if let Some(lighting) = map.get("lighting") {
            validate_lighting(lighting)?;
        }
        let cells = array(map, "tiles", columns * rows, columns * rows)?;
        for cell in cells {
            let id = identifier(cell, "definitionId")?;
            if !tiles.iter().any(|definition| definition["id"] == id) {
                return Err(ServerPixelRoomError::invalid());
            }
            nullable_boolean(cell, "walkableOverride")?;
        }
        let instances = array(map, "furniture", 0, 256)?;
        unique_ids(instances)?;
        let mut occupied = BTreeSet::new();
        for instance in instances {
            identifier(instance, "id")?;
            let definition = definition_for(world, instance)?;
            let point = point(&instance["position"])?;
            let (width, height, _) = furniture_layout(definition, instance)?;
            if point.0 + width > columns || point.1 + height > rows {
                return Err(ServerPixelRoomError::invalid());
            }
            let orientation = allowed(instance, "orientation", &["down", "left", "up", "right"])?;
            if !definition["supportedOrientations"]
                .as_array()
                .ok_or_else(ServerPixelRoomError::invalid)?
                .iter()
                .any(|entry| entry == orientation)
            {
                return Err(ServerPixelRoomError::invalid());
            }
            for cell in furniture_ground_cells(world, instance)? {
                if cell.blocked && !occupied.insert(cell.position.1 * columns + cell.position.0) {
                    return Err(ServerPixelRoomError::invalid());
                }
            }
            if !nullable_field(instance, "actions")?.is_null() {
                validate_actions(&instance["actions"], definition)?;
            }
            let contents = array(instance, "content", 0, 4096)?;
            unique_ids(contents)?;
            for entry in contents {
                identifier(entry, "id")?;
                visible(entry, "authorId", 256)?;
                visible(entry, "authorName", 128)?;
                validate_content_timestamp(visible(entry, "createdAt", 24)?)?;
                validate_content(&entry["content"])?;
            }
            if !nullable_field(instance, "currentContentId")?.is_null() {
                let current = identifier(instance, "currentContentId")?;
                if !contents.iter().any(|entry| entry["id"] == current) {
                    return Err(ServerPixelRoomError::invalid());
                }
            }
            if !nullable_field(instance, "switchedBy")?.is_null() {
                visible(&instance["switchedBy"], "memberId", 256)?;
                visible(&instance["switchedBy"], "displayName", 128)?;
            }
        }
        let portals = array(map, "portals", 0, 64)?;
        unique_ids(portals)?;
        let entry = point(&map["entry"])?;
        if entry.0 >= columns || entry.1 >= rows {
            return Err(ServerPixelRoomError::invalid());
        }
        for portal in portals {
            identifier(portal, "id")?;
            point(&portal["position"])?;
            identifier(portal, "targetMapId")?;
            point(&portal["targetPosition"])?;
            visible(portal, "label", 64)?;
            if portal.get("pairedPortalId").is_some() {
                identifier(portal, "pairedPortalId")?;
            }
        }
        if publish {
            let reachable = reachable_points(world, map, entry)?
                .into_iter()
                .collect::<BTreeSet<_>>();
            if !reachable.contains(&entry) {
                return Err(ServerPixelRoomError::invalid());
            }
            let mut portal_points = BTreeSet::new();
            for portal in portals {
                let position = point(&portal["position"])?;
                if !portal_points.insert(position) || !reachable.contains(&position) {
                    return Err(ServerPixelRoomError::invalid());
                }
                let target_map = maps
                    .iter()
                    .find(|map| map["id"] == portal["targetMapId"])
                    .ok_or_else(ServerPixelRoomError::invalid)?;
                let target = point(&portal["targetPosition"])?;
                if !walkable(world, target_map, target)? {
                    return Err(ServerPixelRoomError::invalid());
                }
                let target_portals = array(target_map, "portals", 0, 64)?;
                if target_portals
                    .iter()
                    .any(|portal| point(&portal["position"]).ok() == Some(target))
                    && !reachable_points(world, target_map, target)?
                        .iter()
                        .any(|point| {
                            !target_portals
                                .iter()
                                .any(|portal| self::point(&portal["position"]).ok() == Some(*point))
                        })
                {
                    return Err(ServerPixelRoomError::invalid());
                }
            }
            for instance in instances {
                let base = point(&instance["position"])?;
                for use_point in array(definition_for(world, instance)?, "usePoints", 0, 16)? {
                    if use_point.get("positions").is_some() {
                        let ground = furniture_use_point(
                            world,
                            map,
                            identifier(instance, "id")?,
                            identifier(use_point, "id")?,
                        )?
                        .0;
                        let connected =
                            connected_furniture_use_cells(world, map, instance, ground)?;
                        if !connected.iter().any(|cell| {
                            std::iter::once(*cell)
                                .chain(neighboring_points(*cell, columns, rows))
                                .any(|point| reachable.contains(&point))
                        }) {
                            return Err(ServerPixelRoomError::invalid());
                        }
                        continue;
                    }
                    let relative = validate_relative_point(&use_point["approach"])?;
                    let approach = (base.0 as i64 + relative.0, base.1 as i64 + relative.1);
                    if approach.0 < 0
                        || approach.1 < 0
                        || !reachable.contains(&(approach.0 as usize, approach.1 as usize))
                    {
                        return Err(ServerPixelRoomError::invalid());
                    }
                }
            }
        }
    }
    collect_world_asset_refs(world)?;
    Ok(())
}

fn validate_furniture_presentation(value: &Value) -> Result<(), ServerPixelRoomError> {
    let columns = integer(&value["footprint"], "columns", 1, 16)?;
    let rows = integer(&value["footprint"], "rows", 1, 16)?;
    if value.get("renderHeight").is_some() {
        integer(value, "renderHeight", rows, 32)?;
    }
    if value.get("capacity").is_some() {
        integer(value, "capacity", 1, 4)?;
    }
    if value.get("defaultAnimationActionId").is_some() {
        identifier(value, "defaultAnimationActionId")?;
    }
    let layer = if value.get("layer").is_some() {
        allowed(value, "layer", &["floor", "object", "wall"])?
    } else {
        "object"
    };
    if layer == "wall" && rows != 1 {
        return Err(ServerPixelRoomError::invalid());
    }
    if value.get("cellRules").is_some() {
        let mut seen = BTreeSet::new();
        for cell in array(value, "cellRules", 0, (columns * rows) as usize)? {
            let point = (
                integer(cell, "x", 0, columns - 1)?,
                integer(cell, "y", 0, rows - 1)?,
            );
            if !seen.insert(point) || (boolean(cell, "blocked")? && layer != "object") {
                return Err(ServerPixelRoomError::invalid());
            }
            boolean(cell, "interactive")?;
        }
    }
    if let Some(shadow) = value.get("shadow") {
        boolean(shadow, "enabled")?;
        decimal(shadow, "width", 0.25, 12.0)?;
        decimal(shadow, "depth", 0.25, 12.0)?;
        decimal(shadow, "opacity", 0.0, 0.6)?;
    }
    if let Some(light) = value.get("light") {
        boolean(light, "enabled")?;
        allowed(light, "kind", &["lamp", "window"])?;
        validate_color(string(light, "color")?)?;
        decimal(light, "radius", 0.5, 12.0)?;
        decimal(light, "intensity", 0.0, 1.0)?;
        if let Some(cell) = light.get("cell") {
            integer(cell, "x", 0, columns - 1)?;
            integer(cell, "y", 0, rows - 1)?;
        }
        if let Some(ids) = light.get("activeActionIds") {
            string_ids(ids, 8)?;
        }
    }
    Ok(())
}

fn validate_character_presentation(value: &Value) -> Result<(), ServerPixelRoomError> {
    if let Some(images) = value.get("directionImages") {
        let images = images
            .as_object()
            .filter(|images| images.len() <= 4)
            .ok_or_else(ServerPixelRoomError::invalid)?;
        for (direction, image) in images {
            if !DIRECTIONS.contains(&direction.as_str()) {
                return Err(ServerPixelRoomError::invalid());
            }
            validate_image(image)?;
        }
    }
    if let Some(animations) = value.get("characterAnimations") {
        let animations = animations
            .as_object()
            .filter(|animations| animations.len() <= CHARACTER_ACTIONS.len())
            .ok_or_else(ServerPixelRoomError::invalid)?;
        for (action, animation) in animations {
            if !CHARACTER_ACTIONS.contains(&action.as_str()) {
                return Err(ServerPixelRoomError::invalid());
            }
            validate_animation(animation)?;
        }
    }
    if let Some(points) = value.get("contactPoints") {
        let points = points
            .as_object()
            .filter(|points| points.len() <= CHARACTER_ACTIONS.len())
            .ok_or_else(ServerPixelRoomError::invalid)?;
        for (action, points) in points {
            if !CHARACTER_ACTIONS.contains(&action.as_str()) {
                return Err(ServerPixelRoomError::invalid());
            }
            validate_direction_points(points, false)?;
        }
    }
    Ok(())
}

fn validate_direction_points(
    value: &Value,
    require_down: bool,
) -> Result<(), ServerPixelRoomError> {
    let points = value
        .as_object()
        .filter(|points| points.len() <= 4 && (!require_down || points.contains_key("down")))
        .ok_or_else(ServerPixelRoomError::invalid)?;
    for (direction, point) in points {
        if !DIRECTIONS.contains(&direction.as_str()) {
            return Err(ServerPixelRoomError::invalid());
        }
        validate_anchor(point)?;
    }
    Ok(())
}

fn validate_lighting(value: &Value) -> Result<(), ServerPixelRoomError> {
    boolean(value, "enabled")?;
    boolean(value, "shadows")?;
    boolean(value, "weatherEffects")?;
    allowed(value, "mode", &["auto", "manual"])?;
    allowed(
        value,
        "phase",
        &[
            "deep-night",
            "dawn",
            "morning",
            "noon",
            "afternoon",
            "evening",
        ],
    )?;
    allowed(
        value,
        "weather",
        &[
            "sunny",
            "partly-cloudy",
            "overcast",
            "light-rain",
            "heavy-rain",
            "light-snow",
            "heavy-snow",
        ],
    )?;
    Ok(())
}

fn validate_animation_action_reference(
    definition: &Value,
    id: &str,
) -> Result<(), ServerPixelRoomError> {
    let action = array(definition, "actions", 0, 8)?
        .iter()
        .find(|action| action["id"] == id)
        .ok_or_else(ServerPixelRoomError::invalid)?;
    if action.get("animationId").is_some_and(|id| {
        id.as_str()
            .is_some_and(|id| definition["animations"].get(id).is_some())
    }) || array(action, "effects", 1, 8)?.iter().any(|effect| {
        effect["kind"] == "animate"
            && effect["animationId"]
                .as_str()
                .is_some_and(|id| definition["animations"].get(id).is_some())
    }) {
        return Ok(());
    }
    Err(ServerPixelRoomError::invalid())
}

fn string_ids(value: &Value, max: usize) -> Result<Vec<&str>, ServerPixelRoomError> {
    let values = value
        .as_array()
        .filter(|values| values.len() <= max)
        .ok_or_else(ServerPixelRoomError::invalid)?;
    let mut seen = BTreeSet::new();
    let mut result = Vec::with_capacity(values.len());
    for value in values {
        let value = value
            .as_str()
            .filter(|value| valid_identifier(value))
            .ok_or_else(ServerPixelRoomError::invalid)?;
        if !seen.insert(value) {
            return Err(ServerPixelRoomError::invalid());
        }
        result.push(value);
    }
    Ok(result)
}

fn validate_image(image: &Value) -> Result<(), ServerPixelRoomError> {
    integer(image, "width", 1, 2048)?;
    integer(image, "height", 1, 2048)?;
    match string(image, "kind")? {
        "asset" => {
            let asset = identifier(image, "assetRef")?;
            if asset.len() != 32
                || !asset
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            {
                return Err(ServerPixelRoomError::invalid());
            }
        }
        "atlas" => {
            let url = string(image, "url")?;
            if !url.starts_with("/pixel-room/")
                || url.contains("..")
                || !url
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
            {
                return Err(ServerPixelRoomError::invalid());
            }
            let columns = integer(image, "columns", 1, 256)?;
            let rows = integer(image, "rows", 1, 256)?;
            integer(image, "column", 0, columns - 1)?;
            integer(image, "row", 0, rows - 1)?;
            if image.get("preset").is_some() && !valid_image_preset(string(image, "preset")?) {
                return Err(ServerPixelRoomError::invalid());
            }
        }
        "builtin" => {
            for key in ["color", "accentColor", "edgeColor"] {
                let color = string(image, key)?;
                if color.len() != 7
                    || !color.starts_with('#')
                    || !color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
                {
                    return Err(ServerPixelRoomError::invalid());
                }
            }
            allowed(
                image,
                "pattern",
                &["solid", "boards", "tiles", "woven", "tatami", "panels"],
            )?;
        }
        _ => return Err(ServerPixelRoomError::invalid()),
    }
    Ok(())
}
fn validate_animations(value: &Value) -> Result<(), ServerPixelRoomError> {
    let groups = value
        .as_object()
        .filter(|groups| groups.len() <= 16)
        .ok_or_else(ServerPixelRoomError::invalid)?;
    for (id, group) in groups {
        if !valid_identifier(id) {
            return Err(ServerPixelRoomError::invalid());
        }
        validate_animation(group)?;
    }
    Ok(())
}
fn validate_animation(value: &Value) -> Result<(), ServerPixelRoomError> {
    let frames = array(value, "frames", 0, 10)?;
    integer(value, "frameDurationMs", 500, 10000)?;
    boolean(value, "loop")?;
    for frame in frames {
        validate_image(frame)?;
        if frames.first().is_some_and(|first| {
            first["width"] != frame["width"] || first["height"] != frame["height"]
        }) {
            return Err(ServerPixelRoomError::invalid());
        }
    }
    if let Some(directions) = value.get("directions") {
        let directions = directions
            .as_object()
            .filter(|directions| directions.len() <= 4)
            .ok_or_else(ServerPixelRoomError::invalid)?;
        for (direction, frames) in directions {
            if !DIRECTIONS.contains(&direction.as_str()) {
                return Err(ServerPixelRoomError::invalid());
            }
            let frames = frames
                .as_array()
                .filter(|frames| frames.len() <= 10)
                .ok_or_else(ServerPixelRoomError::invalid)?;
            for frame in frames {
                validate_image(frame)?;
                if frames.first().is_some_and(|first| {
                    first["width"] != frame["width"] || first["height"] != frame["height"]
                }) {
                    return Err(ServerPixelRoomError::invalid());
                }
            }
        }
    }
    Ok(())
}
fn validate_actions(value: &Value, definition: &Value) -> Result<(), ServerPixelRoomError> {
    let actions = value
        .as_array()
        .filter(|actions| actions.len() <= 8)
        .ok_or_else(ServerPixelRoomError::invalid)?;
    unique_ids(actions)?;
    for action in actions {
        identifier(action, "id")?;
        visible(action, "name", 40)?;
        allowed(action, "duration", &["state", "temporary", "using"])?;
        if action.get("characterAction").is_some() {
            allowed(action, "characterAction", CHARACTER_ACTIONS)?;
        }
        if action.get("characterDirection").is_some() {
            allowed(
                action,
                "characterDirection",
                &["down", "left", "up", "right", "auto"],
            )?;
        }
        if action.get("furnitureInFront").is_some() {
            boolean(action, "furnitureInFront")?;
        }
        if action.get("animationId").is_some()
            && definition["animations"]
                .get(identifier(action, "animationId")?)
                .is_none()
        {
            return Err(ServerPixelRoomError::invalid());
        }
        if let Some(ids) = action.get("usePointIds") {
            for id in string_ids(ids, 16)? {
                if !array(definition, "usePoints", 0, 16)?
                    .iter()
                    .any(|entry| entry["id"] == id)
                {
                    return Err(ServerPixelRoomError::invalid());
                }
            }
        }
        if !nullable_field(action, "usePointId")?.is_null() {
            let point = identifier(action, "usePointId")?;
            if !array(definition, "usePoints", 0, 16)?
                .iter()
                .any(|entry| entry["id"] == point)
            {
                return Err(ServerPixelRoomError::invalid());
            }
        }
        let mut fixed = 0;
        for effect in array(action, "effects", 1, 8)? {
            match string(effect, "kind")? {
                "state" => {
                    visible(effect, "text", 80)?;
                    allowed(effect, "pose", &["standing", "walking", "sitting", "lying"])?;
                }
                "content_add" => {
                    fixed += 1;
                    allowed(effect, "contentKind", &["text", "image", "web"])?;
                }
                "content_view" => {
                    fixed += 1;
                }
                "shortcut" => {
                    fixed += 1;
                    identifier(effect, "bindingId")?;
                }
                "animate" => {
                    let id = identifier(effect, "animationId")?;
                    if definition["animations"].get(id).is_none() {
                        return Err(ServerPixelRoomError::invalid());
                    }
                }
                _ => return Err(ServerPixelRoomError::invalid()),
            }
        }
        if fixed > 1 {
            return Err(ServerPixelRoomError::invalid());
        }
    }
    Ok(())
}
fn validate_content(value: &Value) -> Result<(), ServerPixelRoomError> {
    match string(value, "kind")? {
        "text" => {
            let text = string(value, "text")?;
            if text.chars().count() > 16384
                || text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
            {
                return Err(ServerPixelRoomError::invalid());
            }
        }
        "web" => {
            let url = string(value, "url")?;
            let authority = url
                .strip_prefix("http://")
                .or_else(|| url.strip_prefix("https://"))
                .unwrap_or_default()
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            if url.len() > 2048
                || authority.is_empty()
                || authority.contains('@')
                || url.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            {
                return Err(ServerPixelRoomError::invalid());
            }
            visible(value, "title", 128)?;
        }
        kind @ ("image" | "audio" | "video") => {
            identifier(value, "assetRef")?;
            visible(value, "displayName", 128)?;
            let mime = string(value, "mimeType")?;
            if !mime.starts_with(&format!("{kind}/"))
                || (kind == "image"
                    && !["image/png", "image/jpeg", "image/webp", "image/gif"].contains(&mime))
            {
                return Err(ServerPixelRoomError::invalid());
            }
        }
        _ => return Err(ServerPixelRoomError::invalid()),
    }
    Ok(())
}
fn content_text_chars(value: &Value) -> usize {
    if value["kind"] == "text" {
        value["text"]
            .as_str()
            .map_or(usize::MAX, |text| text.chars().count())
    } else {
        0
    }
}
fn validate_anchor(value: &Value) -> Result<(), ServerPixelRoomError> {
    for key in ["x", "y"] {
        if !value[key]
            .as_f64()
            .is_some_and(|number| number.is_finite() && (0.0..=1.0).contains(&number))
        {
            return Err(ServerPixelRoomError::invalid());
        }
    }
    Ok(())
}
fn validate_color(color: &str) -> Result<(), ServerPixelRoomError> {
    if color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        Ok(())
    } else {
        Err(ServerPixelRoomError::invalid())
    }
}
fn valid_image_preset(value: &str) -> bool {
    let parts = value.split(':').collect::<Vec<_>>();
    match parts.as_slice() {
        ["art", "furniture", key, direction] => {
            !key.is_empty()
                && key.len() <= 40
                && key.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
                })
                && DIRECTIONS.contains(direction)
        }
        ["anim", "furniture", key, direction, frame] => {
            ["chair", "tv", "fireplace", "cabinet", "lamp"].contains(key)
                && DIRECTIONS.contains(direction)
                && frame.len() == 1
                && frame.as_bytes()[0].is_ascii_digit()
        }
        _ => false,
    }
}
fn validate_relative_point(value: &Value) -> Result<(i64, i64), ServerPixelRoomError> {
    let column = value["column"]
        .as_i64()
        .filter(|number| (-64..=63).contains(number))
        .ok_or_else(ServerPixelRoomError::invalid)?;
    let row = value["row"]
        .as_i64()
        .filter(|number| (-64..=63).contains(number))
        .ok_or_else(ServerPixelRoomError::invalid)?;
    Ok((column, row))
}
fn point(value: &Value) -> Result<(usize, usize), ServerPixelRoomError> {
    Ok((
        integer(value, "column", 0, 63)? as usize,
        integer(value, "row", 0, 63)? as usize,
    ))
}
fn definition_for<'a>(
    world: &'a Value,
    instance: &Value,
) -> Result<&'a Value, ServerPixelRoomError> {
    let id = identifier(instance, "definitionId")?;
    let version = integer(instance, "definitionVersion", 1, u32::MAX as u64)?;
    array(world, "furnitureDefinitions", 0, 256)?
        .iter()
        .find(|definition| definition["id"] == id && definition["version"] == version)
        .ok_or_else(ServerPixelRoomError::invalid)
}
fn walkable(
    world: &Value,
    map: &Value,
    point: (usize, usize),
) -> Result<bool, ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    if point.0 >= columns || point.1 >= rows {
        return Ok(false);
    }
    if !tile_walkable(world, map, point)? {
        return Ok(false);
    }
    for instance in array(map, "furniture", 0, 256)? {
        if furniture_ground_cells(world, instance)?
            .iter()
            .any(|cell| cell.blocked && cell.position == point)
        {
            return Ok(false);
        }
    }
    Ok(true)
}
fn tile_walkable(
    world: &Value,
    map: &Value,
    point: (usize, usize),
) -> Result<bool, ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    if point.0 >= columns || point.1 >= rows {
        return Ok(false);
    }
    let tile = &array(map, "tiles", columns * rows, columns * rows)?[point.1 * columns + point.0];
    let definition = array(world, "tileDefinitions", 1, 256)?
        .iter()
        .find(|definition| definition["id"] == tile["definitionId"])
        .ok_or_else(ServerPixelRoomError::invalid)?;
    Ok(nullable_boolean(tile, "walkableOverride")?.unwrap_or(boolean(definition, "walkable")?))
}
fn reachable_points(
    world: &Value,
    map: &Value,
    start: (usize, usize),
) -> Result<Vec<(usize, usize)>, ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    let mask = walkability_mask(world, map)?;
    if start.0 >= columns || start.1 >= rows || !mask[start.1 * columns + start.0] {
        return Ok(Vec::new());
    }
    let mut seen = vec![false; columns * rows];
    let mut queue = VecDeque::from([start]);
    seen[start.1 * columns + start.0] = true;
    let mut result = Vec::new();
    while let Some(point) = queue.pop_front() {
        result.push(point);
        for (column, row) in [
            (point.0 as isize - 1, point.1 as isize),
            (point.0 as isize + 1, point.1 as isize),
            (point.0 as isize, point.1 as isize - 1),
            (point.0 as isize, point.1 as isize + 1),
        ] {
            if column < 0 || row < 0 || column >= columns as isize || row >= rows as isize {
                continue;
            }
            let next = (column as usize, row as usize);
            let index = next.1 * columns + next.0;
            if !seen[index] && mask[index] {
                seen[index] = true;
                queue.push_back(next);
            }
        }
    }
    Ok(result)
}
fn nearest_walkable(
    world: &Value,
    map: &Value,
    start: (usize, usize),
) -> Result<(usize, usize), ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    let mask = walkability_mask(world, map)?;
    let mut candidates = (0..columns * rows)
        .map(|index| (index % columns, index / columns))
        .collect::<Vec<_>>();
    candidates.sort_by_key(|point| point.0.abs_diff(start.0) + point.1.abs_diff(start.1));
    for point in candidates {
        if mask[point.1 * columns + point.0] {
            return Ok(point);
        }
    }
    Err(ServerPixelRoomError::corrupt())
}
fn walkability_mask(world: &Value, map: &Value) -> Result<Vec<bool>, ServerPixelRoomError> {
    let columns = integer(map, "columns", 4, 64)? as usize;
    let rows = integer(map, "rows", 4, 64)? as usize;
    let definitions = array(world, "tileDefinitions", 1, 256)?.iter().map(|definition| Ok((identifier(definition, "id")?, boolean(definition, "walkable")?))).collect::<Result<BTreeMap<_, _>, ServerPixelRoomError>>()?;
    let mut mask = array(map, "tiles", columns * rows, columns * rows)?.iter().map(|cell| {
        let definition = definitions.get(identifier(cell, "definitionId")?).ok_or_else(ServerPixelRoomError::invalid)?;
        Ok(nullable_boolean(cell, "walkableOverride")?.unwrap_or(*definition))
    }).collect::<Result<Vec<_>, ServerPixelRoomError>>()?;
    for instance in array(map, "furniture", 0, 256)? {
        for cell in furniture_ground_cells(world, instance)? {
            if cell.position.0 >= columns || cell.position.1 >= rows {
                return Err(ServerPixelRoomError::invalid());
            }
            if cell.blocked {
                mask[cell.position.1 * columns + cell.position.0] = false;
            }
        }
    }
    Ok(mask)
}
fn unique_ids(values: &[Value]) -> Result<(), ServerPixelRoomError> {
    let mut seen = BTreeSet::new();
    for value in values {
        if !seen.insert(identifier(value, "id")?) {
            return Err(ServerPixelRoomError::invalid());
        }
    }
    Ok(())
}
fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str, ServerPixelRoomError> {
    value[key]
        .as_str()
        .ok_or_else(ServerPixelRoomError::invalid)
}
fn identifier<'a>(value: &'a Value, key: &str) -> Result<&'a str, ServerPixelRoomError> {
    let value = string(value, key)?;
    if valid_identifier(value) {
        Ok(value)
    } else {
        Err(ServerPixelRoomError::invalid())
    }
}
fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}
fn visible<'a>(value: &'a Value, key: &str, max: usize) -> Result<&'a str, ServerPixelRoomError> {
    let value = string(value, key)?;
    if value.trim().is_empty() || value.chars().count() > max || value.chars().any(char::is_control)
    {
        Err(ServerPixelRoomError::invalid())
    } else {
        Ok(value)
    }
}
fn integer(value: &Value, key: &str, min: u64, max: u64) -> Result<u64, ServerPixelRoomError> {
    value[key]
        .as_u64()
        .filter(|number| *number >= min && *number <= max)
        .ok_or_else(ServerPixelRoomError::invalid)
}
fn decimal(value: &Value, key: &str, min: f64, max: f64) -> Result<f64, ServerPixelRoomError> {
    value[key]
        .as_f64()
        .filter(|number| number.is_finite() && *number >= min && *number <= max)
        .ok_or_else(ServerPixelRoomError::invalid)
}
fn boolean(value: &Value, key: &str) -> Result<bool, ServerPixelRoomError> {
    value[key]
        .as_bool()
        .ok_or_else(ServerPixelRoomError::invalid)
}
fn nullable_boolean(value: &Value, key: &str) -> Result<Option<bool>, ServerPixelRoomError> {
    if nullable_field(value, key)?.is_null() {
        Ok(None)
    } else {
        Ok(Some(boolean(value, key)?))
    }
}
fn nullable_field<'a>(value: &'a Value, key: &str) -> Result<&'a Value, ServerPixelRoomError> {
    value.get(key).ok_or_else(ServerPixelRoomError::invalid)
}
fn validate_content_timestamp(value: &str) -> Result<(), ServerPixelRoomError> {
    let bytes = value.as_bytes();
    if bytes.len() != 24 || ![4, 7, 10, 13, 16, 19, 23].into_iter().zip(*b"--T::.Z").all(|(index, separator)| bytes[index] == separator) || bytes.iter().enumerate().any(|(index, byte)| ![4, 7, 10, 13, 16, 19, 23].contains(&index) && !byte.is_ascii_digit()) {
        return Err(ServerPixelRoomError::invalid());
    }
    let number = |start: usize, end: usize| bytes[start..end].iter().fold(0_u32, |value, byte| value * 10 + u32::from(byte - b'0'));
    let year = number(0, 4);
    let month = number(5, 7);
    let day = number(8, 10);
    let days = match month { 1 | 3 | 5 | 7 | 8 | 10 | 12 => 31, 4 | 6 | 9 | 11 => 30, 2 => if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) { 29 } else { 28 }, _ => 0 };
    if day == 0 || day > days || number(11, 13) > 23 || number(14, 16) > 59 || number(17, 19) > 59 { return Err(ServerPixelRoomError::invalid()); }
    Ok(())
}
fn allowed<'a>(
    value: &'a Value,
    key: &str,
    choices: &[&str],
) -> Result<&'a str, ServerPixelRoomError> {
    let value = string(value, key)?;
    if choices.contains(&value) {
        Ok(value)
    } else {
        Err(ServerPixelRoomError::invalid())
    }
}
fn array<'a>(
    value: &'a Value,
    key: &str,
    min: usize,
    max: usize,
) -> Result<&'a Vec<Value>, ServerPixelRoomError> {
    value[key]
        .as_array()
        .filter(|values| values.len() >= min && values.len() <= max)
        .ok_or_else(ServerPixelRoomError::invalid)
}
fn optional_array<'a>(
    value: &'a Value,
    key: &str,
    max: usize,
) -> Result<&'a [Value], ServerPixelRoomError> {
    match value.get(key) {
        None => Ok(&[]),
        Some(_) => Ok(array(value, key, 0, max)?.as_slice()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_world() -> Value {
        let image = json!({"kind":"builtin","color":"#778877","accentColor":"#aabbcc","edgeColor":"#223344","pattern":"solid","width":24,"height":24});
        let entry = json!({"column":12,"row":15});
        let tiles = (0..24*18).map(|index| json!({"definitionId":if index < 24 || index >= 24*17 || index % 24 == 0 || index % 24 == 23 { "wall" } else { "floor" },"walkableOverride":null})).collect::<Vec<_>>();
        let instance = json!({"id":"bookshelf","definitionId":"bookcase","definitionVersion":1,"position":{"column":3,"row":3},"orientation":"down","blockingOverride":null,"actions":null,"content":[],"currentContentId":null,"switchedBy":null});
        json!({
            "schemaVersion":3,"id":"test-room","revision":0,"name":"Room","ownerId":"member-a","stylePackId":"test",
            "tileDefinitions":[{"id":"floor","version":1,"name":"Floor","walkable":true,"image":image,"animations":{},"layer":"ground"},{"id":"wall","version":1,"name":"Wall","walkable":false,"image":image,"animations":{},"layer":"wall"}],
            "furnitureDefinitions":[{"id":"bookcase","version":1,"name":"Bookcase","category":"test","footprint":{"columns":2,"rows":2},"blocking":true,"image":image,"anchor":{"x":0.5,"y":1},"animations":{},"supportedOrientations":["down"],"orientationImages":{},"usePoints":[{"id":"front","approach":{"column":0,"row":2},"position":{"column":0,"row":2},"direction":"up","pose":"standing","capacity":1}],"actions":[]}],
            "maps":[{"id":"home","name":"Home","ownership":{"kind":"personal","ownerId":"member-a"},"columns":24,"rows":18,"tiles":tiles,"furniture":[instance],"entry":entry,"portals":[{"id":"home-exit","position":{"column":12,"row":16},"targetMapId":"yard","targetPosition":entry,"label":"Yard"}]},{"id":"yard","name":"Yard","ownership":{"kind":"personal","ownerId":"member-a"},"columns":24,"rows":18,"tiles":tiles,"furniture":[],"entry":entry,"portals":[{"id":"yard-home","position":{"column":12,"row":16},"targetMapId":"home","targetPosition":entry,"label":"Home"}]}],
            "avatars":[{"id":"owner","ownerId":"member-a","name":"A","image":image,"anchor":{"x":0.5,"y":1},"headAnchor":{"x":0.5,"y":0},"poses":{}},{"id":"beichen","ownerId":"member-a","name":"Beichen","image":image,"anchor":{"x":0.5,"y":1},"headAnchor":{"x":0.5,"y":0},"poses":{}}]
        })
    }

    fn member_context(role_kind: ServerRoleKind) -> PixelRoomMemberContext {
        PixelRoomMemberContext {
            workspace_id: "aa".repeat(16),
            member_id: "member-a".to_owned(),
            display_name: "A".to_owned(),
            role_id: "all_members".to_owned(),
            role_kind,
            is_local_owner: false,
        }
    }

    fn normalized_bed_world() -> Value {
        let mut world = test_world();
        let definition = &mut world["furnitureDefinitions"][0];
        definition["footprint"] = json!({"columns":2,"rows":3});
        definition["renderHeight"] = json!(5);
        definition["capacity"] = json!(2);
        definition["usePoints"] = json!([{"id":"front","label":"Bed","position":{"column":0,"row":0},"approach":{"column":0,"row":-1},"direction":"down","pose":"lying","capacity":1,"positions":{"down":{"x":0.25,"y":0.4}}}]);
        let mut instance = world["maps"][0]["furniture"][0].clone();
        instance["position"] = json!({"column":3,"row":1});
        world["maps"][0]["furniture"] = json!([instance]);
        world
    }

    #[test]
    fn shared_template_and_frame_limits_match_the_frontend_world_contract() {
        let mut world: Value = serde_json::from_str(WORLD_TEMPLATE).expect("template");
        assert!(validate_world(&world, true).is_ok());
        world["furnitureDefinitions"][0]["animations"]["slow"] =
            json!({"frames":[],"frameDurationMs":1000,"loop":true});
        assert!(validate_world(&world, true).is_ok());
        world["furnitureDefinitions"][0]["animations"]["slow"]["frames"] =
            json!(vec![world["furnitureDefinitions"][0]["image"].clone(); 11]);
        assert!(validate_world(&world, false).is_err());
    }
    #[test]
    fn zero_and_one_way_portals_publish_but_a_blocked_entry_remains_a_draft() {
        let mut world = test_world();
        for map in world["maps"].as_array_mut().expect("maps") {
            map["portals"] = json!([]);
        }
        assert!(validate_world(&world, true).is_ok());
        let original = test_world();
        let mut portal = original["maps"][0]["portals"][0].clone();
        portal["pairedPortalId"] = json!("future-return");
        world["maps"][0]["portals"] = json!([portal]);
        assert!(validate_world(&world, true).is_ok());
        world["maps"][0]["portals"][0]["pairedPortalId"] = json!("invalid id");
        assert!(validate_world(&world, false).is_err());
        world["maps"][0]["portals"] = json!([]);
        world["maps"][0]["entry"] = json!({"column":0,"row":0});
        assert!(validate_world(&world, false).is_ok());
        assert!(validate_world(&world, true).is_err());
    }

    #[test]
    fn a_single_standable_entry_satisfies_a_portal_free_published_space() {
        let mut world = test_world();
        for map in world["maps"].as_array_mut().expect("maps") {
            let columns = map["columns"].as_u64().expect("columns") as usize;
            let entry = point(&map["entry"]).expect("entry");
            map["furniture"] = json!([]);
            map["portals"] = json!([]);
            for (index, tile) in map["tiles"].as_array_mut().expect("tiles").iter_mut().enumerate() {
                tile["walkableOverride"] = json!(index == entry.1 * columns + entry.0);
            }
        }
        assert!(validate_world(&world, true).is_ok());
        world["maps"][0]["tiles"].as_array_mut().expect("tiles").iter_mut().for_each(|tile| tile["walkableOverride"] = json!(false));
        assert!(validate_world(&world, true).is_err());
        assert!(validate_world(&world, false).is_ok());
    }
    #[test]
    fn required_nullable_fields_and_canonical_dates_cannot_corrupt_a_saved_world() {
        let mut world: Value = serde_json::from_str(WORLD_TEMPLATE).expect("template");
        world["maps"][0]["furniture"][0].as_object_mut().expect("instance").remove("currentContentId");
        assert!(validate_world(&world, false).is_err());
        assert!(validate_content_timestamp("2024-02-29T12:30:10.000Z").is_ok());
        assert!(validate_content_timestamp("2023-02-29T12:30:10.000Z").is_err());
        assert!(validate_content_timestamp("2024-01-01T25:30:10.000Z").is_err());
        assert!(validate_content_timestamp("not a date").is_err());
    }
    #[test]
    fn retained_legacy_lists_and_long_text_are_readable_but_cannot_grow_past_new_limits() {
        let mut world: Value = serde_json::from_str(WORLD_TEMPLATE).expect("template");
        let context = PixelRoomMemberContext { workspace_id: "aa".repeat(16), member_id: "member-a".to_owned(), display_name: "A".to_owned(), role_id: "all_members".to_owned(), role_kind: ServerRoleKind::Member, is_local_owner: false };
        let entries = (0..101).map(|index| json!({"id":format!("legacy-{index}"),"authorId":"member-a","authorName":"A","createdAt":"1970-01-01T00:00:00.000Z","content":{"kind":"text","text":if index == 0 { "a".repeat(5000) } else { "legacy".to_owned() }}})).collect::<Vec<_>>();
        world["maps"][0]["furniture"][0]["content"] = json!(entries);
        assert!(validate_world(&world, false).is_ok());
        let mut same = world.clone();
        assert!(authorize_world_change(&world, &mut same, &context, ServerPixelRoomWorldSaveMode::Shared).is_ok());
        same["maps"][0]["furniture"][0]["content"].as_array_mut().expect("entries").push(json!({"id":"new","authorId":"member-a","authorName":"A","createdAt":"1970-01-01T00:00:00.000Z","content":{"kind":"text","text":"new"}}));
        assert!(authorize_world_change(&world, &mut same, &context, ServerPixelRoomWorldSaveMode::Shared).is_err());
    }
    #[test]
    fn shared_current_switch_requires_the_authenticated_switcher() {
        let mut world: Value = serde_json::from_str(WORLD_TEMPLATE).expect("template");
        world["maps"][0]["furniture"][0]["content"] = json!([{"id":"note","authorId":"member-b","authorName":"B","createdAt":"1970-01-01T00:00:00.000Z","content":{"kind":"text","text":"shared"}}]);
        let context = PixelRoomMemberContext { workspace_id: "aa".repeat(16), member_id: "member-a".to_owned(), display_name: "Actual A".to_owned(), role_id: "all_members".to_owned(), role_kind: ServerRoleKind::Member, is_local_owner: false };
        let mut candidate = world.clone();
        candidate["maps"][0]["furniture"][0]["currentContentId"] = json!("note");
        candidate["maps"][0]["furniture"][0]["switchedBy"] = json!({"memberId":"member-b","displayName":"B"});
        assert!(authorize_world_change(&world, &mut candidate, &context, ServerPixelRoomWorldSaveMode::Shared).is_err());
        candidate["maps"][0]["furniture"][0]["switchedBy"] = json!({"memberId":"member-a","displayName":"spoof name"});
        assert!(authorize_world_change(&world, &mut candidate, &context, ServerPixelRoomWorldSaveMode::Shared).is_ok());
        assert_eq!(candidate["maps"][0]["furniture"][0]["switchedBy"]["displayName"], "Actual A");
    }
    #[test]
    fn members_edit_only_their_maps_and_own_content_shared_mode_cannot_publish_structure() {
        let mut world: Value = serde_json::from_str(WORLD_TEMPLATE).expect("template");
        world["maps"][0]["ownership"] = json!({"kind":"personal","ownerId":"member-a"});
        let context = PixelRoomMemberContext {
            workspace_id: "aa".repeat(16),
            member_id: "member-a".to_owned(),
            display_name: "A".to_owned(),
            role_id: "all_members".to_owned(),
            role_kind: ServerRoleKind::Member,
            is_local_owner: false,
        };
        let mut next = world.clone();
        next["maps"][0]["name"] = json!("my changes");
        assert!(
            authorize_world_change(
                &world,
                &mut next,
                &context,
                ServerPixelRoomWorldSaveMode::Draft
            )
            .is_ok()
        );
        assert!(
            authorize_world_change(
                &world,
                &mut next,
                &context,
                ServerPixelRoomWorldSaveMode::Shared
            )
            .is_err()
        );
        next["maps"][1]["name"] = json!("other changes");
        assert!(
            authorize_world_change(
                &world,
                &mut next,
                &context,
                ServerPixelRoomWorldSaveMode::Draft
            )
            .is_err()
        );
    }

    #[test]
    fn retired_world_helper_does_not_grant_public_creation_or_foreign_rooms_to_remote_roles() {
        let mut world = test_world();
        world["maps"][0]["ownership"] = json!({"kind":"public"});
        world["maps"][1]["ownership"] = json!({"kind":"personal","ownerId":"member-b"});
        for role in [ServerRoleKind::CoreAdministrator, ServerRoleKind::Administrator, ServerRoleKind::Member] {
            let context = member_context(role);
            let mut candidate = world.clone();
            candidate["maps"][1]["name"] = json!("foreign layout");
            assert!(authorize_world_change(&world, &mut candidate, &context, ServerPixelRoomWorldSaveMode::Draft).is_err());
            candidate = world.clone();
            candidate["maps"].as_array_mut().expect("maps").remove(1);
            assert!(authorize_world_change(&world, &mut candidate, &context, ServerPixelRoomWorldSaveMode::Draft).is_err());
            candidate = world.clone();
            let mut public = world["maps"][0].clone();
            public["id"] = json!("public-created");
            public["portals"] = json!([]);
            candidate["maps"].as_array_mut().expect("maps").push(public);
            // This helper belongs to the retired independent world store. Remote role
            // labels never represent the original native owner, including named core admins.
            assert_eq!(authorize_world_change(&world, &mut candidate, &context, ServerPixelRoomWorldSaveMode::Draft)
                .expect_err("remote public creation remains retired").kind(), ServerPixelRoomErrorKind::StructureForbidden);
        }
        let mut native = member_context(ServerRoleKind::CoreAdministrator);
        native.is_local_owner = true;
        let mut native_candidate = world.clone();
        let mut public = world["maps"][0].clone();
        public["id"] = json!("native-created"); public["portals"] = json!([]);
        native_candidate["maps"].as_array_mut().expect("maps").push(public);
        assert!(authorize_world_change(&world, &mut native_candidate, &native, ServerPixelRoomWorldSaveMode::Draft).is_ok());
        let mut candidate = world.clone();
        let mut private = world["maps"][1].clone();
        private["id"] = json!("my-space");
        private["ownership"]["ownerId"] = json!("member-a");
        private["portals"] = json!([]);
        candidate["maps"].as_array_mut().expect("maps").push(private);
        assert!(authorize_world_change(&world, &mut candidate, &member_context(ServerRoleKind::Member), ServerPixelRoomWorldSaveMode::Draft).is_ok());
    }

    #[test]
    fn formal_extensions_validate_and_collect_all_directional_assets() {
        let mut world = test_world();
        let image = json!({"kind":"asset","assetRef":"1".repeat(32),"width":24,"height":24});
        let atlas = json!({"kind":"atlas","url":"/pixel-room/v3/furniture.png","columns":1,"rows":1,"column":0,"row":0,"width":24,"height":24,"preset":"art:furniture:chair:left"});
        let definition = &mut world["furnitureDefinitions"][0];
        definition["image"] = atlas;
        definition["renderHeight"] = json!(5);
        definition["layer"] = json!("object");
        definition["capacity"] = json!(4);
        definition["cellRules"] = json!([{"x":0,"y":0,"blocked":true,"interactive":true}]);
        definition["shadow"] = json!({"enabled":true,"width":2.25,"depth":1.5,"opacity":0.4});
        definition["light"] = json!({"enabled":true,"kind":"lamp","cell":{"x":0,"y":0},"color":"#F1DA87","radius":4.5,"intensity":0.8,"activeActionIds":["switch"]});
        definition["defaultAnimationActionId"] = json!("switch");
        definition["animations"] = json!({"on":{"frames":[],"directions":{"down":[],"left":[image.clone()]},"frameDurationMs":500,"loop":true}});
        definition["actions"] = json!([{"id":"switch","name":"Switch","usePointId":"front","usePointIds":["front"],"duration":"state","characterAction":"work-seated","characterDirection":"auto","furnitureInFront":true,"animationId":"on","effects":[{"kind":"state","text":"Working","pose":"sitting"}]}]);
        definition["usePoints"][0]["label"] = json!("Seat");
        definition["usePoints"][0]["positions"] = json!({"down":{"x":0.5,"y":0.75}});
        world["avatars"][0]["characterId"] = json!("builtin.owner");
        world["avatars"][0]["directionImages"] = json!({"left":image.clone()});
        world["avatars"][0]["characterAnimations"] = json!({"walk":{"frames":[],"directions":{"down":vec![image.clone();10],"left":[]},"frameDurationMs":1000,"loop":true}});
        world["avatars"][0]["contactPoints"] = json!({"sit":{"down":{"x":0.5,"y":0.85}}});
        world["characterDefinitions"] = json!([{"id":"personal-character","ownerId":"member-a","name":"Personal","image":{"kind":"asset","assetRef":"2".repeat(32),"width":24,"height":24},"characterAnimations":{"idle":{"frames":[],"directions":{"up":[image.clone()]},"frameDurationMs":2000,"loop":true}},"contactPoints":{"lie":{"left":{"x":0.55,"y":0.6}}}}]);
        world["maps"][0]["outdoor"] = json!(false);
        world["maps"][0]["wallHeight"] = json!(3);
        world["maps"][0]["lighting"] = json!({"enabled":true,"shadows":true,"mode":"manual","phase":"evening","weather":"light-rain","weatherEffects":true});
        assert!(validate_world(&world, false).is_ok());
        assert_eq!(
            collect_world_asset_refs(&world).expect("all references"),
            BTreeSet::from(["1".repeat(32), "2".repeat(32)])
        );
        let mut excess = world.clone();
        excess["avatars"][0]["characterAnimations"]["walk"]["directions"]["down"]
            .as_array_mut()
            .expect("frames")
            .push(image);
        assert!(validate_world(&excess, false).is_err());
        let mut invalid = world.clone();
        invalid["furnitureDefinitions"][0]["light"]["activeActionIds"] = json!(["missing"]);
        assert!(validate_world(&invalid, false).is_err());
        invalid = world.clone();
        invalid["characterDefinitions"][0]["contactPoints"]["lie"]["left"]["y"] = json!(1.01);
        assert!(validate_world(&invalid, false).is_err());
        for preset in [
            "anim:furniture:tv:right:9",
            "art:furniture:writing_desk:down",
        ] {
            assert!(valid_image_preset(preset));
        }
        for preset in [
            "anim:actor:owner:down:0",
            "anim:furniture:tv:right:10",
            "art:furniture:chair:diagonal",
            "javascript:alert(1)",
        ] {
            assert!(!valid_image_preset(preset));
        }
    }

    #[test]
    fn normalized_use_points_require_a_connected_edge_not_an_outside_headboard_floor() {
        let mut world = normalized_bed_world();
        assert!(validate_world(&world, true).is_ok());
        let map = &world["maps"][0];
        let instance = &map["furniture"][0];
        assert_eq!(
            furniture_use_point(
                &world,
                map,
                identifier(instance, "id").expect("id"),
                "front"
            )
            .expect("point"),
            ((3, 1), 1)
        );
        assert_eq!(
            connected_furniture_use_cells(&world, map, instance, (3, 1))
                .expect("connected bed")
                .len(),
            6
        );
        let columns = map["columns"].as_u64().expect("columns") as usize;
        for row in 1..=4 {
            for column in 2..=5 {
                if !(3..=4).contains(&column) || row == 4 {
                    world["maps"][0]["tiles"][row * columns + column]["walkableOverride"] =
                        json!(false);
                }
            }
        }
        assert!(validate_world(&world, false).is_ok());
        assert!(validate_world(&world, true).is_err());
    }

    #[test]
    fn rotated_cell_masks_and_floor_layers_match_the_frontend_geometry() {
        for (direction, blocked) in [
            ("down", (4, 4)),
            ("left", (6, 4)),
            ("up", (5, 6)),
            ("right", (4, 5)),
        ] {
            let mut world = normalized_bed_world();
            let image = world["furnitureDefinitions"][0]["image"].clone();
            world["furnitureDefinitions"][0]["supportedOrientations"] =
                json!(["down", "left", "up", "right"]);
            world["furnitureDefinitions"][0]["orientationImages"] =
                json!({"left":image,"up":image,"right":image});
            world["furnitureDefinitions"][0]["cellRules"] = json!([{"x":0,"y":0,"blocked":true,"interactive":false},{"x":1,"y":2,"blocked":false,"interactive":true}]);
            world["maps"][0]["furniture"][0]["position"] = json!({"column":4,"row":4});
            world["maps"][0]["furniture"][0]["orientation"] = json!(direction);
            let map = &world["maps"][0];
            let cells = furniture_ground_cells(&world, &map["furniture"][0]).expect("mask");
            assert_eq!(
                cells
                    .iter()
                    .filter(|cell| cell.blocked)
                    .map(|cell| cell.position)
                    .collect::<Vec<_>>(),
                vec![blocked]
            );
            assert_eq!(cells.iter().filter(|cell| cell.interactive).count(), 1);
            assert!(!walkable(&world, map, blocked).expect("collision"));
            assert!(validate_world(&world, false).is_ok());
            world["furnitureDefinitions"][0]["layer"] = json!("floor");
            world["furnitureDefinitions"][0]["cellRules"][0]["blocked"] = json!(false);
            assert!(walkable(&world, &world["maps"][0], blocked).expect("floor"));
            assert!(validate_world(&world, false).is_ok());
        }
    }

    #[test]
    fn shared_appearance_saves_are_owned_even_for_administrators_and_publication_preserves_others()
    {
        let mut world = test_world();
        world["avatars"][0]["ownerId"] = json!("member-a");
        world["avatars"][1]["ownerId"] = json!("member-b");
        let image = world["avatars"][0]["image"].clone();
        world["characterDefinitions"] = json!([{"id":"a-character","ownerId":"member-a","name":"A","image":image},{"id":"b-character","ownerId":"member-b","name":"B","image":image}]);
        let member = member_context(ServerRoleKind::Member);
        let mut candidate = world.clone();
        candidate["avatars"][0]["characterId"] = json!("a-character");
        candidate["characterDefinitions"][0]["name"] = json!("Changed A");
        assert!(
            authorize_world_change(
                &world,
                &mut candidate,
                &member,
                ServerPixelRoomWorldSaveMode::Shared
            )
            .is_ok()
        );
        let mut forbidden = candidate.clone();
        forbidden["characterDefinitions"][1]["name"] = json!("Changed B");
        assert!(
            authorize_world_change(
                &world,
                &mut forbidden,
                &member_context(ServerRoleKind::CoreAdministrator),
                ServerPixelRoomWorldSaveMode::Shared
            )
            .is_err()
        );
        forbidden = candidate.clone();
        forbidden["furnitureDefinitions"][0]["renderHeight"] = json!(5);
        assert!(
            authorize_world_change(
                &world,
                &mut forbidden,
                &member,
                ServerPixelRoomWorldSaveMode::Shared
            )
            .is_err()
        );
        candidate["avatars"]
            .as_array_mut()
            .expect("avatars")
            .remove(1);
        candidate["characterDefinitions"]
            .as_array_mut()
            .expect("characters")
            .remove(1);
        merge_published_shared_fields(&world, &mut candidate, "member-a")
            .expect("preserve other owners");
        assert_eq!(candidate["avatars"][1], world["avatars"][1]);
        assert_eq!(
            candidate["characterDefinitions"][1],
            world["characterDefinitions"][1]
        );
    }

    #[test]
    fn private_definition_changes_cannot_mutate_another_maps_shared_definition() {
        let mut world = test_world();
        world["maps"][0]["ownership"] = json!({"kind":"personal","ownerId":"member-a"});
        let context = member_context(ServerRoleKind::Member);
        let mut candidate = world.clone();
        candidate["furnitureDefinitions"][0]["renderHeight"] = json!(5);
        assert!(
            authorize_world_change(
                &world,
                &mut candidate,
                &context,
                ServerPixelRoomWorldSaveMode::Draft
            )
            .is_ok()
        );
        world["maps"][1] = world["maps"][0].clone();
        world["maps"][1]["id"] = json!("other-house");
        world["maps"][1]["ownership"] = json!({"kind":"personal","ownerId":"member-b"});
        candidate = world.clone();
        candidate["furnitureDefinitions"][0]["renderHeight"] = json!(5);
        assert!(
            authorize_world_change(
                &world,
                &mut candidate,
                &context,
                ServerPixelRoomWorldSaveMode::Draft
            )
            .is_err()
        );
    }

    #[test]
    fn new_private_rooms_have_safe_template_entries_without_automatic_portals() {
        let mut template = test_world();
        template["maps"][0]["furniture"] = json!([]);
        template["maps"][0]["entry"] = json!({"column":7,"row":10});
        template["maps"][0]["portals"][0]["position"] = json!({"column":9,"row":12});
        let unchanged = template.clone();
        let private =
            private_map_for_member(&template, &template, "member-a", "A").expect("private map");
        assert_eq!(private["entry"], template["maps"][0]["entry"]);
        assert_eq!(private["portals"], json!([]));
        assert_eq!(private["ownership"], json!({"kind":"personal","ownerId":"member-a"}));
        assert_eq!(template, unchanged);
        template["maps"][0]["entry"] = json!({"column":0,"row":0});
        let repaired = private_map_for_member(&template, &template, "member-a", "A").expect("safe fallback");
        assert!(walkable(&template, &repaired, point(&repaired["entry"]).expect("entry")).expect("standable entry"));
        template["maps"][0]["tiles"].as_array_mut().expect("tiles").iter_mut().for_each(|tile| tile["walkableOverride"] = json!(false));
        assert!(private_map_for_member(&template, &template, "member-a", "A").is_err());
        let curated: Value = serde_json::from_str(WORLD_TEMPLATE).expect("template");
        let private = private_map_for_member(&curated, &curated, "member-a", "A").expect("curated room");
        assert_eq!(private["entry"], curated["maps"][2]["entry"]);
        assert!(walkable(&curated, &private, point(&private["entry"]).expect("entry")).expect("standable entry"));
        assert_eq!(private["portals"], json!([]));
    }

    #[test]
    fn new_private_room_entries_use_the_saved_worlds_definition_masks() {
        let mut template = test_world();
        template["maps"][0]["furniture"] = json!([]);
        template["maps"][0]["tiles"][10 * 24 + 7]["walkableOverride"] = json!(true);
        let mut saved = template.clone();
        for tile in saved["tileDefinitions"].as_array_mut().expect("definitions") {
            tile["walkable"] = json!(false);
        }
        let private = private_map_for_member(&template, &saved, "member-a", "A").expect("current mask entry");
        assert_eq!(private["entry"], json!({"column":7,"row":10}));
        assert!(walkable(&saved, &private, (7, 10)).expect("actual standable entry"));
        template["maps"][0]["tiles"][10 * 24 + 7]["walkableOverride"] = Value::Null;
        assert!(private_map_for_member(&template, &saved, "member-a", "A").is_err());
    }

    #[test]
    fn wall_mounted_use_cells_connect_to_adjacent_floor_without_opening_the_wall() {
        let mut world = normalized_bed_world();
        world["furnitureDefinitions"][0]["footprint"] = json!({"columns":2,"rows":1});
        world["furnitureDefinitions"][0]["layer"] = json!("wall");
        world["furnitureDefinitions"][0]["blocking"] = json!(false);
        world["furnitureDefinitions"][0]["cellRules"] = json!([{"x":0,"y":0,"blocked":false,"interactive":true},{"x":1,"y":0,"blocked":false,"interactive":true}]);
        world["maps"][0]["furniture"][0]["position"] = json!({"column":3,"row":0});
        assert!(validate_world(&world, true).is_ok());
        assert_eq!(
            connected_furniture_use_cells(
                &world,
                &world["maps"][0],
                &world["maps"][0]["furniture"][0],
                (3, 0)
            )
            .expect("wall area"),
            vec![(3, 0), (4, 0)]
        );
        assert!(!walkable(&world, &world["maps"][0], (3, 0)).expect("wall remains blocked"));
        assert_eq!(
            system_character_action(ServerPixelRoomPresenceActivity::Status),
            ServerPixelRoomWorldCharacterAction::Work
        );
        assert_eq!(
            system_character_action(ServerPixelRoomPresenceActivity::Idle),
            ServerPixelRoomWorldCharacterAction::Idle
        );
    }
}
