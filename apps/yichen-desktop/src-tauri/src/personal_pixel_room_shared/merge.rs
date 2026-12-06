use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::identity::{RoomMapOwner, require_native_candidate};
use super::patch::definition_key;

pub(crate) fn publish(source: &super::super::Source, current: &Value, candidate: &Value,
    base: Option<&Value>) -> Result<Value, &'static str> {
    require_native_candidate(source, candidate, current)?;
    let mut merged = candidate.clone();
    let base_maps = base.map(|base| keyed(base, "maps", false)).transpose()?.unwrap_or_default();
    let candidates = keyed(candidate, "maps", false)?;
    let current_maps = keyed(current, "maps", false)?;
    let mut maps = candidate["maps"].as_array().ok_or("pixel_room.world_invalid")?.clone();
    let mut protected_ids = BTreeSet::new();
    for (id, map) in &current_maps {
        match RoomMapOwner::parse(map)? {
            RoomMapOwner::NativePerson(owner) if owner.as_str() == source.owner_id => continue,
            RoomMapOwner::NativePerson(_) => return Err("pixel_room.owner_mismatch"),
            _ => {},
        }
        protected_ids.insert(id.clone());
        let wanted = candidates.get(id).copied();
        if wanted.is_some_and(|wanted| wanted["ownership"] != map["ownership"]) {
            return Err("pixel_room.map_identity_changed");
        }
        let selected = match wanted {
            // Whole-world publication is not a deletion port for current shared/member maps.
            None => *map,
            Some(wanted) => resolve_shared(Some(*map), Some(wanted), base_maps.get(id).copied(), base.is_some())?
                .ok_or("pixel_room.map_identity_changed")?,
        };
        if let Some(existing) = maps.iter_mut().find(|candidate| candidate["id"] == map["id"]) {
            *existing = selected.clone();
        } else { maps.push(selected.clone()); }
    }
    if maps.len() > 32 { return Err("pixel_room.space_capacity_reached"); }
    merged["maps"] = Value::Array(maps);
    for (field, versioned) in [("tileDefinitions", false), ("furnitureDefinitions", true)] {
        merge_referenced_definitions(&mut merged, current, candidate, base, field, versioned, &protected_ids)?;
    }
    yichen_server::merge_pixel_room_published_shared_fields(current, &mut merged, &source.owner_id)
        .map_err(|_| "pixel_room.world_invalid")?;
    yichen_server::validate_pixel_room_world_document(&merged, true).map_err(|_| "pixel_room.world_invalid")?;
    Ok(merged)
}

fn resolve_shared<'a>(current: Option<&'a Value>, candidate: Option<&'a Value>, base: Option<&Value>,
    has_base: bool) -> Result<Option<&'a Value>, &'static str> {
    if candidate == current { return Ok(current); }
    if !has_base || base.is_none() { return Err("pixel_room.shared_draft_requires_review"); }
    if candidate == base { return Ok(current); }
    if current == base { return Ok(candidate); }
    Err("pixel_room.shared_draft_conflict")
}

fn keyed<'a>(world: &'a Value, field: &str, versioned: bool) -> Result<BTreeMap<String, &'a Value>, &'static str> {
    let mut keyed = BTreeMap::new();
    for value in world[field].as_array().ok_or("pixel_room.world_invalid")? {
        if keyed.insert(definition_key(value, versioned)?, value).is_some() { return Err("pixel_room.world_invalid"); }
    }
    Ok(keyed)
}

fn merge_referenced_definitions(merged: &mut Value, current: &Value, candidate: &Value, base: Option<&Value>,
    field: &str, versioned: bool, protected: &BTreeSet<String>) -> Result<(), &'static str> {
    let old = keyed(current, field, versioned)?;
    let proposed = keyed(candidate, field, versioned)?;
    let before = base.map(|base| keyed(base, field, versioned)).transpose()?.unwrap_or_default();
    let mut referenced = BTreeSet::new();
    for map in merged["maps"].as_array().ok_or("pixel_room.world_invalid")? {
        if !map["id"].as_str().is_some_and(|id| protected.contains(id)) { continue; }
        for item in map[if versioned { "furniture" } else { "tiles" }].as_array().ok_or("pixel_room.world_invalid")? {
            let id = item["definitionId"].as_str().ok_or("pixel_room.world_invalid")?;
            let key = if versioned { format!("{id}:{}", item["definitionVersion"].as_u64().ok_or("pixel_room.world_invalid")?) }
                else { id.into() };
            referenced.insert(key);
        }
    }
    let mut definitions = candidate[field].as_array().ok_or("pixel_room.world_invalid")?.clone();
    for key in referenced {
        let Some(previous) = old.get(&key).copied() else { continue; };
        let wanted = proposed.get(&key).copied();
        let selected = if wanted.is_none() { previous }
            else { resolve_shared(Some(previous), wanted, before.get(&key).copied(), base.is_some())?
                .ok_or("pixel_room.definition_conflict")? };
        if let Some(value) = definitions.iter_mut().find(|value| definition_key(value, versioned).as_ref() == Ok(&key)) {
            *value = selected.clone();
        } else { definitions.push(selected.clone()); }
    }
    if definitions.len() > 256 { return Err("pixel_room.definition_capacity_reached"); }
    merged[field] = Value::Array(definitions);
    Ok(())
}
