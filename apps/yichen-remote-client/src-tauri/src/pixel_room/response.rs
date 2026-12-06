use std::collections::BTreeSet;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use yichen_contracts::{RemoteAuthenticatedSession, ServerPixelRoomWorldChannel, ServerPixelRoomWorldPresencePage,
    ServerPixelRoomWorldPresenceUpdateResult, ServerPixelRoomWorldReadRange, ServerPixelRoomWorldWriteProgress,
    SERVER_PIXEL_ROOM_WORLD_MAX_BYTES};

use super::{PixelRoomMutation, PixelRoomRead};
use super::request::WORLD_READ_WIRE_SAFE_BYTES;

const INVALID: &str = "remote.capability_response_invalid";

fn decode<T: DeserializeOwned>(data: &Value, field: &str) -> Result<T, &'static str> {
    serde_json::from_value(data.get(field).cloned().ok_or(INVALID)?).map_err(|_| INVALID)
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

impl PixelRoomRead {
    pub(super) fn validate_result(&self, data: &Value, session: &RemoteAuthenticatedSession) -> Result<Value, &'static str> {
        match self {
            Self::World { byte_offset, max_bytes, expected_revision, expected_source_revision } => {
                let range: ServerPixelRoomWorldReadRange = decode(data, "range")?;
                let source = range.published_source.as_ref().ok_or(INVALID)?;
                let end = (*byte_offset as usize).checked_add(range.fragment.len()).ok_or(INVALID)?;
                if Some(&range.current_member_id) != session.member_id.as_ref()
                    || range.source_channel != ServerPixelRoomWorldChannel::Published || range.revision != range.source_revision
                    || expected_revision.is_some_and(|revision| revision != range.revision)
                    || expected_source_revision.is_some_and(|revision| revision != range.source_revision)
                    || range.total_byte_length == 0 || range.total_byte_length as usize > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES
                    || range.fragment.len() > (*max_bytes).min(WORLD_READ_WIRE_SAFE_BYTES) as usize
                    || end > range.total_byte_length as usize || (*byte_offset < range.total_byte_length && range.fragment.is_empty())
                    || range.next_byte_offset != (end < range.total_byte_length as usize).then_some(end as u32)
                    || !hex(&source.owner_person_id, 64) || !hex(&source.personal_workspace_id, 32)
                    || !hex(&source.owner_member_id, 32) || source.framework_actor_id.as_ref().is_some_and(|actor| !hex(actor, 32)) {
                    return Err(INVALID);
                }
                Ok(json!({"range":range}))
            }
            Self::Presences {} => {
                let page: ServerPixelRoomWorldPresencePage = decode(data, "snapshot")?;
                if Some(&page.current_member_id) != session.member_id.as_ref() || page.actors.len() > 64
                    || page.server_now_unix_ms == Some(0) || page.server_utc_offset_minutes.is_some_and(|offset| !(-840..=840).contains(&offset)) {
                    return Err(INVALID);
                }
                let mut ids = BTreeSet::new();
                for actor in &page.actors {
                    if !ids.insert(&actor.actor_id) || actor.actor_id.is_empty() || actor.actor_id.len() > 128
                        || actor.member_id.as_ref().is_some_and(|member| !hex(member, 32))
                        || actor.map_id.is_empty() || actor.map_id.chars().count() > 128
                        || actor.position.column >= 64 || actor.position.row >= 64 { return Err(INVALID); }
                }
                Ok(json!({"snapshot":page}))
            }
        }
    }
}

impl PixelRoomMutation {
    pub(super) fn validate_result(&self, data: &Value, _: &RemoteAuthenticatedSession) -> Result<(), &'static str> {
        match self {
            Self::MapPart { part } => {
                let progress: ServerPixelRoomWorldWriteProgress = decode(data, "progress")?;
                if progress.upload_id != part.upload_id || progress.received_parts != part.part_index + 1
                    || progress.committed != (progress.received_parts == part.part_count)
                    || (!progress.committed && (progress.changed || progress.revision != part.expected_revision))
                    || (progress.committed && progress.revision != part.expected_revision.checked_add(u64::from(progress.changed)).ok_or(INVALID)?) {
                    return Err(INVALID);
                }
            }
            Self::Abort { .. } => if data.get("aborted") != Some(&Value::Bool(true)) { return Err(INVALID); },
            Self::Presence { .. } => {
                let result: ServerPixelRoomWorldPresenceUpdateResult = decode(data, "result")?;
                if !result.accepted { return Err(INVALID); }
            }
        }
        Ok(())
    }
}
