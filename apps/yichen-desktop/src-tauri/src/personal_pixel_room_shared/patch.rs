use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use super::identity::{ServerMemberRoomOwner, require_member_map};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MapPatch {
    pub map: Value,
    #[serde(default)]
    pub added_tile_definitions: Vec<Value>,
    #[serde(default)]
    pub added_furniture_definitions: Vec<Value>,
}

pub(super) fn apply(current: &Value, map_id: &str, member: &ServerMemberRoomOwner,
    display_name: &str, patch: MapPatch) -> Result<Value, &'static str> {
    let previous = current["maps"].as_array().ok_or("pixel_room.world_invalid")?
        .iter().find(|map| map["id"] == map_id).ok_or("pixel_room.map_not_found")?;
    require_member_map(previous, member)?;
    if patch.map["id"] != previous["id"] || patch.map["ownership"] != previous["ownership"] {
        return Err("pixel_room.map_identity_changed");
    }
    authorize_content(previous, &patch.map, member.member_id(), display_name)?;
    let references = yichen_server::collect_pixel_room_world_asset_refs(&patch.map)
        .map_err(|_| "pixel_room.world_invalid")?;
    let published_assets = yichen_server::collect_pixel_room_world_asset_refs(current)
        .map_err(|_| "pixel_room.world_invalid")?;
    let mut added_assets = references;
    for definition in patch.added_tile_definitions.iter().chain(&patch.added_furniture_definitions) {
        added_assets.extend(yichen_server::collect_pixel_room_world_asset_refs(definition)
            .map_err(|_| "pixel_room.world_invalid")?);
    }
    // New asset bytes need a T3 canonical owner receipt; mere existence in native SQLite is not authority.
    if !added_assets.is_subset(&published_assets) { return Err("pixel_room.asset_reference_forbidden"); }
    let mut world = current.clone();
    append_definitions(&mut world, "tileDefinitions", patch.added_tile_definitions, false, &patch.map)?;
    append_definitions(&mut world, "furnitureDefinitions", patch.added_furniture_definitions, true, &patch.map)?;
    for map in world["maps"].as_array_mut().ok_or("pixel_room.world_invalid")? {
        if map["id"] == map_id { *map = patch.map.clone(); }
    }
    yichen_server::validate_pixel_room_world_document(&world, true).map_err(|_| "pixel_room.world_invalid")?;
    Ok(world)
}

fn append_definitions(world: &mut Value, field: &str, added: Vec<Value>, versioned: bool, map: &Value)
    -> Result<(), &'static str> {
    if added.len() > 256 { return Err("pixel_room.definition_capacity_reached"); }
    let existing = world[field].as_array_mut().ok_or("pixel_room.world_invalid")?;
    let references = definition_references(map, versioned)?;
    let mut submitted = BTreeSet::new();
    for definition in added {
        let key = definition_key(&definition, versioned)?;
        if !submitted.insert(key.clone()) { return Err("pixel_room.definition_conflict"); }
        if let Some(previous) = existing.iter().find(|old| definition_key(old, versioned).as_ref() == Ok(&key)) {
            if previous != &definition { return Err("pixel_room.definition_conflict"); }
            continue;
        }
        if !references.contains(&key) { return Err("pixel_room.definition_unreferenced"); }
        if existing.len() >= 256 { return Err("pixel_room.definition_capacity_reached"); }
        existing.push(definition);
    }
    Ok(())
}

pub(super) fn definition_key(definition: &Value, versioned: bool) -> Result<String, &'static str> {
    let id = definition["id"].as_str().filter(|id| !id.is_empty()).ok_or("pixel_room.world_invalid")?;
    if versioned {
        let version = definition["version"].as_u64().ok_or("pixel_room.world_invalid")?;
        Ok(format!("{id}:{version}"))
    } else { Ok(id.into()) }
}

fn definition_references(map: &Value, furniture: bool) -> Result<BTreeSet<String>, &'static str> {
    let items = map[if furniture { "furniture" } else { "tiles" }].as_array().ok_or("pixel_room.world_invalid")?;
    items.iter().map(|item| {
        let id = item["definitionId"].as_str().ok_or("pixel_room.world_invalid")?;
        if furniture {
            Ok(format!("{id}:{}", item["definitionVersion"].as_u64().ok_or("pixel_room.world_invalid")?))
        } else { Ok(id.into()) }
    }).collect()
}

fn by_id<'a>(value: &'a Value, field: &str) -> Result<BTreeMap<&'a str, &'a Value>, &'static str> {
    let mut items = BTreeMap::new();
    for item in value[field].as_array().ok_or("pixel_room.world_invalid")? {
        let id = item["id"].as_str().ok_or("pixel_room.world_invalid")?;
        if items.insert(id, item).is_some() { return Err("pixel_room.world_invalid"); }
    }
    Ok(items)
}

fn authorize_content(previous: &Value, candidate: &Value, author: &str, display_name: &str) -> Result<(), &'static str> {
    let old = by_id(previous, "furniture")?;
    let new = by_id(candidate, "furniture")?;
    for (id, furniture) in &old {
        if !new.contains_key(id) && by_id(furniture, "content")?.values().any(|entry| entry["authorId"] != author) {
            return Err("pixel_room.content_forbidden");
        }
    }
    for (id, furniture) in &new {
        let before = old.get(id).copied();
        let entries = by_id(furniture, "content")?;
        let originals = before.map(|value| by_id(value, "content")).transpose()?.unwrap_or_default();
        for (entry_id, entry) in &entries {
            if originals.get(entry_id) == Some(entry) { continue; }
            if entry["authorId"] != author || entry["authorName"] != display_name
                || originals.get(entry_id).is_some_and(|old| old["authorId"] != author) {
                return Err("pixel_room.content_forbidden");
            }
        }
        for (entry_id, entry) in originals {
            if !entries.contains_key(entry_id) && entry["authorId"] != author { return Err("pixel_room.content_forbidden"); }
        }
        if before.is_none_or(|old| old["switchedBy"] != furniture["switchedBy"])
            && !furniture["switchedBy"].is_null()
            && (furniture["switchedBy"]["memberId"] != author || furniture["switchedBy"]["displayName"] != display_name) {
            return Err("pixel_room.content_forbidden");
        }
        if before.is_none_or(|old| old["currentContentId"] != furniture["currentContentId"])
            && !furniture["currentContentId"].is_null() && furniture["switchedBy"]["memberId"] != author {
            return Err("pixel_room.content_forbidden");
        }
    }
    Ok(())
}
