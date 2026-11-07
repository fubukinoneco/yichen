use serde_json::{Value, json};

use super::identity::{RoomMapOwner, ServerMemberRoomOwner, require_source_characters};

pub(super) struct InitializedSpaces {
    pub world: Value,
    pub public_map_id: String,
    pub member_map_id: String,
    pub changed: bool,
}

pub(super) fn missing_spaces(current: &Value, source: &super::super::Source,
    member: &ServerMemberRoomOwner, display_name: &str) -> Result<InitializedSpaces, &'static str> {
    require_source_characters(source, current)?;
    let maps = current["maps"].as_array().ok_or("pixel_room.world_invalid")?;
    let mut public = None;
    let mut private = None;
    for map in maps {
        match RoomMapOwner::parse(map)? {
            RoomMapOwner::Public if public.is_none() => public = map["id"].as_str().map(str::to_owned),
            RoomMapOwner::ServerMember(owner) if owner == *member && private.is_none() =>
                private = map["id"].as_str().map(str::to_owned),
            RoomMapOwner::NativePerson(owner) if owner.as_str() != source.owner_id =>
                return Err("pixel_room.owner_mismatch"),
            _ => {},
        }
    }
    let missing = usize::from(public.is_none()) + usize::from(private.is_none());
    if maps.len() + missing > 32 { return Err("pixel_room.space_capacity_reached"); }
    let floor = current["tileDefinitions"].as_array().ok_or("pixel_room.world_invalid")?
        .iter().find(|tile| tile["walkable"] == true && tile["layer"] == "ground")
        .and_then(|tile| tile["id"].as_str()).ok_or("pixel_room.no_legal_initial_tile")?;
    let public_map_id = public.unwrap_or_else(|| "shared-public".into());
    let member_map_id = private.unwrap_or_else(|| member.room_id());
    let public_entry = maps.iter().find(|map| map["id"] == public_map_id)
        .map(|map| map["entry"].clone()).unwrap_or_else(|| json!({"column":1,"row":1}));
    let mut world = current.clone();
    let target = world["maps"].as_array_mut().ok_or("pixel_room.world_invalid")?;
    if !target.iter().any(|map| map["ownership"]["kind"] == "public") {
        if target.iter().any(|map| map["id"] == public_map_id) { return Err("pixel_room.map_identity_changed"); }
        target.push(small_map(&public_map_id, "Public space", json!({"kind":"public"}), floor, None));
    }
    if !target.iter().any(|map| map["ownership"]["ownerId"] == member.map_owner_key()) {
        if target.iter().any(|map| map["id"] == member_map_id) { return Err("pixel_room.map_identity_changed"); }
        super::super::visible(display_name, 64)?;
        target.push(small_map(&member_map_id, display_name,
            json!({"kind":"personal","ownerId":member.map_owner_key()}), floor, Some((&public_map_id, public_entry))));
    }
    Ok(InitializedSpaces { world, public_map_id, member_map_id, changed: missing != 0 })
}

fn small_map(id: &str, name: &str, ownership: Value, floor: &str, exit: Option<(&str, Value)>) -> Value {
    json!({"id":id,"name":name,"ownership":ownership,"columns":4,"rows":4,"outdoor":false,
        "wallHeight":3,"entry":{"column":1,"row":1},
        "tiles":(0..16).map(|_| json!({"definitionId":floor,"walkableOverride":null})).collect::<Vec<_>>(),
        "furniture":[],"portals":exit.map(|(target, entry)| vec![json!({"id":format!("{id}-exit"),
            "position":{"column":2,"row":2},"targetMapId":target,
            "targetPosition":entry,"label":"Public space"})]).unwrap_or_default(),
        "lighting":{"enabled":true,"shadows":true,"mode":"auto","phase":"noon",
            "weather":"sunny","weatherEffects":true}})
}
