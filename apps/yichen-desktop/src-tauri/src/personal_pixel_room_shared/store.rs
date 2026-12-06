use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use yichen_contracts::IdempotencyResultOrigin;

use super::{SharedMapPart, SharedRoomCall, SharedRoomMember};
use super::patch::MapPatch;
use super::super::{Source, db_error, sql_number, load_world, persist_world, validate_assets,
    prune_transfers, mutation_replay, WORLD_MAX_BYTES, TRANSFER_TTL_MS,
    REPLAY_LIMIT, REPLAY_TTL_MS};

const SCHEMA: &str = "
ALTER TABLE world_uploads ADD COLUMN actor_kind TEXT NOT NULL DEFAULT 'native' CHECK(actor_kind IN ('native','member'));
ALTER TABLE world_uploads ADD COLUMN published_workspace_id TEXT;
ALTER TABLE world_uploads ADD COLUMN member_id TEXT;
ALTER TABLE world_uploads ADD COLUMN map_id TEXT;
ALTER TABLE world_uploads ADD COLUMN expected_source_revision INTEGER;
CREATE TABLE draft_publish_base(singleton INTEGER PRIMARY KEY CHECK(singleton=1),world_json TEXT NOT NULL CHECK(length(CAST(world_json AS BLOB))<=2097152));
PRAGMA user_version=5;";

pub(crate) fn upgrade(connection: &Connection) -> Result<(), &'static str> {
    let version: u32 = connection.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(db_error)?;
    match version {
        4 => connection.execute_batch(&format!("BEGIN IMMEDIATE;{SCHEMA}COMMIT;")).map_err(db_error),
        5 | 6 => Ok(()),
        _ => Err("pixel_room.future_version"),
    }
}

pub(super) fn initialize<G>(connection: &mut Connection, source: &Source, member: &SharedRoomMember,
    before_commit: impl FnOnce() -> Result<G, &'static str>) -> Result<Value, &'static str> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| "pixel_room.storage_busy")?;
    let result = initialize_tx(&tx, source, member)?;
    let _commit_guard = before_commit()?;
    tx.commit().map_err(db_error)?;
    Ok(result)
}

pub(super) fn initialize_tx(tx: &Transaction<'_>, source: &Source, member: &SharedRoomMember) -> Result<Value, &'static str> {
    let (current, revision) = load_world(tx, source, "published")?;
    let mut spaces = super::initialize::missing_spaces(&current, source, &member.owner, &member.display_name)?;
    let revision = if spaces.changed { revision.checked_add(1).ok_or("pixel_room.storage_corrupt")? } else { revision };
    if spaces.changed {
        spaces.world["revision"] = json!(revision);
        yichen_server::validate_pixel_room_world_document(&spaces.world, true).map_err(|_| "pixel_room.world_invalid")?;
        validate_assets(tx, &spaces.world)?;
        persist_world(tx, "published", &spaces.world, revision)?;
    }
    Ok(json!({"revision":revision,"public_map_id":spaces.public_map_id,
        "member_map_id":spaces.member_map_id,"changed":spaces.changed}))
}

pub(super) fn invoke<G>(connection: &mut Connection, source: &Source, member: &SharedRoomMember,
    call: SharedRoomCall, now: u64, before_commit: impl FnOnce() -> Result<G, &'static str>)
    -> Result<(Value, Option<IdempotencyResultOrigin>), &'static str> {
    if matches!(call, SharedRoomCall::Initialize) {
        return initialize(connection, source, member, before_commit).map(|result| (result, None));
    }
    call.validate()?;
    let mutation = call.mutation_id().ok_or("remote.idempotency_required")?;
    let replay_key = member.owner.replay_key(mutation);
    let fingerprint = call.fingerprint()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate).map_err(|_| "pixel_room.storage_busy")?;
    tx.execute("DELETE FROM replays WHERE mutation_id IN (SELECT mutation_id FROM replays WHERE expires_ms<=?1 LIMIT 16)",
        [sql_number(now)?]).map_err(db_error)?;
    if let Some(result) = mutation_replay(&tx, &replay_key, &fingerprint, None)? {
        let _commit_guard = before_commit()?;
        return Ok((result, Some(IdempotencyResultOrigin::Reused)));
    }
    let count: i64 = tx.query_row("SELECT count(*) FROM replays", [], |row| row.get(0)).map_err(db_error)?;
    if count >= REPLAY_LIMIT { return Err("remote.idempotency_capacity_reached"); }
    prune_transfers(&tx, now)?;
    let result = match call {
        SharedRoomCall::MapPart(part) => write_map_part(&tx, source, member, part, now),
        SharedRoomCall::Abort(abort) => abort_map_upload(&tx, member, &abort.upload_id),
        SharedRoomCall::Initialize => unreachable!(),
    }?;
    tx.execute("INSERT INTO replays(mutation_id,fingerprint,result_json,expires_ms) VALUES(?1,?2,?3,?4)",
        params![replay_key, fingerprint, serde_json::to_string(&result).map_err(|_| "pixel_room.invalid_payload")?,
            sql_number(now.saturating_add(REPLAY_TTL_MS))?]).map_err(db_error)?;
    let _commit_guard = before_commit()?;
    tx.commit().map_err(db_error)?;
    Ok((result, Some(IdempotencyResultOrigin::Executed)))
}

fn write_map_part(tx: &Transaction<'_>, source: &Source, member: &SharedRoomMember,
    part: SharedMapPart, now: u64) -> Result<Value, &'static str> {
    let (current, revision) = load_world(tx, source, "published")?;
    super::identity::require_published_source(source, &current)?;
    let map = current["maps"].as_array().ok_or("pixel_room.world_invalid")?.iter()
        .find(|map| map["id"] == part.map_id).ok_or("pixel_room.map_not_found")?;
    super::identity::require_member_map(map, &member.owner)?;
    if revision != part.expected_revision { return Err("pixel_room.revision_conflict"); }
    if part.part_index == 0 {
        let open: i64 = tx.query_row("SELECT count(*) FROM world_uploads", [], |row| row.get(0)).map_err(db_error)?;
        if open >= 2 { return Err("pixel_room.upload_capacity_reached"); }
        tx.execute("INSERT INTO world_uploads(upload_id,mode,expected_revision,part_count,total_bytes,expires_ms,actor_kind,published_workspace_id,member_id,map_id)
            VALUES(?1,'member_map',?2,?3,?4,?5,'member',?6,?7,?8)",
            params![part.upload_id, sql_number(part.expected_revision)?, part.part_count, part.total_byte_length as i64,
                sql_number(now.saturating_add(TRANSFER_TTL_MS))?, member.owner.workspace_id(), member.owner.member_id(), part.map_id])
            .map_err(db_error)?;
    }
    let row = tx.query_row("SELECT expected_revision,part_count,total_bytes,received_parts,received_bytes,expires_ms,
            actor_kind,published_workspace_id,member_id,map_id FROM world_uploads WHERE upload_id=?1 AND mode='member_map'",
        [&part.upload_id], |row| Ok((row.get::<_,u64>(0)?,row.get::<_,u16>(1)?,row.get::<_,usize>(2)?,
            row.get::<_,u16>(3)?,row.get::<_,usize>(4)?,row.get::<_,u64>(5)?,row.get::<_,String>(6)?,
            row.get::<_,String>(7)?,row.get::<_,String>(8)?,row.get::<_,String>(9)?)))
        .optional().map_err(db_error)?.ok_or("pixel_room.upload_expired")?;
    if row.0 != part.expected_revision || row.1 != part.part_count || row.2 != part.total_byte_length
        || row.3 != part.part_index || row.5 <= now || row.6 != "member"
        || row.7 != member.owner.workspace_id() || row.8 != member.owner.member_id() || row.9 != part.map_id {
        return Err("pixel_room.upload_offset_conflict");
    }
    let received = row.4 + part.fragment.len();
    if received > part.total_byte_length { return Err("pixel_room.invalid_payload"); }
    tx.execute("INSERT INTO world_parts(upload_id,part_index,fragment) VALUES(?1,?2,?3)",
        params![part.upload_id, part.part_index, part.fragment]).map_err(db_error)?;
    let complete = part.part_index + 1 == part.part_count;
    let mut changed = false;
    let mut next_revision = revision;
    if complete {
        if received != part.total_byte_length { return Err("pixel_room.invalid_payload"); }
        let encoded = {
            let mut statement = tx.prepare("SELECT fragment FROM world_parts WHERE upload_id=?1 ORDER BY part_index").map_err(db_error)?;
            let mut encoded = String::with_capacity(part.total_byte_length);
            for piece in statement.query_map([&part.upload_id], |row| row.get::<_,String>(0)).map_err(db_error)? {
                encoded.push_str(&piece.map_err(db_error)?);
            }
            encoded
        };
        let patch: MapPatch = serde_json::from_str(&encoded).map_err(|_| "pixel_room.invalid_payload")?;
        let mut world = super::patch::apply(&current, &part.map_id, &member.owner, &member.display_name, patch)?;
        if world != current {
            next_revision = revision.checked_add(1).ok_or("pixel_room.storage_corrupt")?;
            world["revision"] = json!(next_revision);
            validate_assets(tx, &world)?;
            persist_world(tx, "published", &world, next_revision)?;
            changed = true;
        }
        tx.execute("DELETE FROM world_uploads WHERE upload_id=?1", [&part.upload_id]).map_err(db_error)?;
    } else {
        tx.execute("UPDATE world_uploads SET received_parts=?2,received_bytes=?3 WHERE upload_id=?1",
            params![part.upload_id, part.part_index+1, received as i64]).map_err(db_error)?;
    }
    Ok(json!({"progress":{"upload_id":part.upload_id,"received_parts":part.part_index+1,
        "committed":complete,"changed":changed,"revision":next_revision}}))
}

fn abort_map_upload(tx: &Transaction<'_>, member: &SharedRoomMember, upload_id: &str) -> Result<Value, &'static str> {
    let row = tx.query_row("SELECT actor_kind,published_workspace_id,member_id FROM world_uploads WHERE upload_id=?1",
        [upload_id], |row| Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?)))
        .optional().map_err(db_error)?;
    if row.is_some_and(|row| row.0 != "member" || row.1.as_deref() != Some(member.owner.workspace_id())
        || row.2.as_deref() != Some(member.owner.member_id())) { return Err("pixel_room.upload_forbidden"); }
    tx.execute("DELETE FROM world_uploads WHERE upload_id=?1", [upload_id]).map_err(db_error)?;
    Ok(json!({"aborted":true}))
}

pub(crate) fn capture_draft_base(tx: &Transaction<'_>, source: &Source, expected_source_revision: Option<u64>)
    -> Result<(), &'static str> {
    let draft_exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM documents WHERE channel='draft')", [], |row| row.get(0)).map_err(db_error)?;
    let base_exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM draft_publish_base)", [], |row| row.get(0)).map_err(db_error)?;
    // Existing legacy drafts never acquire a guessed base from a newer publication.
    if draft_exists || base_exists { return Ok(()); }
    let Some(expected) = expected_source_revision else { return Ok(()); };
    let (base, revision) = load_world(tx, source, "published")?;
    if expected != revision { return Err("pixel_room.revision_conflict"); }
    save_base(tx, &base)
}

pub(crate) fn load_base(tx: &Transaction<'_>) -> Result<Option<Value>, &'static str> {
    tx.query_row("SELECT world_json FROM draft_publish_base WHERE singleton=1", [], |row| row.get::<_,String>(0))
        .optional().map_err(db_error)?.map(|encoded| serde_json::from_str(&encoded).map_err(|_| "pixel_room.storage_corrupt")).transpose()
}

pub(crate) fn save_base(tx: &Transaction<'_>, candidate: &Value) -> Result<(), &'static str> {
    let encoded = serde_json::to_string(candidate).map_err(|_| "pixel_room.world_invalid")?;
    if encoded.len() > WORLD_MAX_BYTES { return Err("pixel_room.world_too_large"); }
    tx.execute("INSERT INTO draft_publish_base(singleton,world_json) VALUES(1,?1) ON CONFLICT(singleton) DO UPDATE SET world_json=excluded.world_json",
        [encoded]).map_err(db_error)?;
    Ok(())
}

pub(super) fn validate_part(part: &SharedMapPart) -> Result<(), &'static str> {
    part.validate().map_err(|_| "pixel_room.invalid_payload")
}
