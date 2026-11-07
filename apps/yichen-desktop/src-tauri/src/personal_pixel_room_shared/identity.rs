use serde_json::Value;
use yichen_identity::PersonId;

#[derive(Clone, PartialEq, Eq)]
struct PublishedWorkspaceId(String);
#[derive(Clone, PartialEq, Eq)]
struct ServerMemberId(String);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ServerMemberRoomOwner {
    workspace_id: PublishedWorkspaceId,
    member_id: ServerMemberId,
}

impl ServerMemberRoomOwner {
    pub(super) fn parse(workspace_id: &str, member_id: &str) -> Result<Self, &'static str> {
        super::super::lower_hex(workspace_id, 32)?;
        super::super::lower_hex(member_id, 32)?;
        Ok(Self { workspace_id: PublishedWorkspaceId(workspace_id.into()), member_id: ServerMemberId(member_id.into()) })
    }

    pub(crate) fn workspace_id(&self) -> &str { &self.workspace_id.0 }
    pub(crate) fn member_id(&self) -> &str { &self.member_id.0 }
    pub(crate) fn map_owner_key(&self) -> String {
        format!("member:{}:{}", self.workspace_id(), self.member_id())
    }
    pub(super) fn room_id(&self) -> String {
        format!("member-room-{}-{}", self.workspace_id(), self.member_id())
    }
    pub(super) fn replay_key(&self, mutation_id: &str) -> String {
        format!("{}:{mutation_id}", self.map_owner_key())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum RoomMapOwner {
    NativePerson(PersonId),
    ServerMember(ServerMemberRoomOwner),
    Public,
}

impl RoomMapOwner {
    pub(super) fn parse(map: &Value) -> Result<Self, &'static str> {
        match map["ownership"]["kind"].as_str() {
            Some("public") => Ok(Self::Public),
            Some("personal") => {
                let key = map["ownership"]["ownerId"].as_str().ok_or("pixel_room.owner_mismatch")?;
                if let Some(pair) = key.strip_prefix("member:") {
                    let (workspace, member) = pair.split_once(':').ok_or("pixel_room.owner_mismatch")?;
                    Ok(Self::ServerMember(ServerMemberRoomOwner::parse(workspace, member)
                        .map_err(|_| "pixel_room.owner_mismatch")?))
                } else {
                    Ok(Self::NativePerson(PersonId::parse(key).map_err(|_| "pixel_room.owner_mismatch")?))
                }
            }
            _ => Err("pixel_room.owner_mismatch"),
        }
    }
}

pub(super) fn require_member_map(map: &Value, member: &ServerMemberRoomOwner) -> Result<(), &'static str> {
    match RoomMapOwner::parse(map)? {
        RoomMapOwner::Public => Ok(()),
        RoomMapOwner::ServerMember(owner) if owner == *member => Ok(()),
        _ => Err("pixel_room.map_edit_denied"),
    }
}

pub(super) fn require_source_characters(source: &super::super::Source, world: &Value) -> Result<(), &'static str> {
    if world["ownerId"] != source.owner_id
        || world["avatars"].as_array().is_none_or(|avatars| avatars.iter().any(|avatar| avatar["ownerId"] != source.owner_id))
        || world.get("characterDefinitions").is_some_and(|characters| characters.as_array()
            .is_none_or(|characters| characters.iter().any(|character| character["ownerId"] != source.owner_id))) {
        return Err("pixel_room.owner_mismatch");
    }
    Ok(())
}

pub(crate) fn require_published_source(source: &super::super::Source, world: &Value) -> Result<(), &'static str> {
    require_source_characters(source, world)?;
    for map in world["maps"].as_array().ok_or("pixel_room.world_invalid")? {
        if let RoomMapOwner::NativePerson(owner) = RoomMapOwner::parse(map)? {
            if owner.as_str() != source.owner_id { return Err("pixel_room.owner_mismatch"); }
        }
    }
    Ok(())
}

pub(crate) fn require_native_candidate(source: &super::super::Source, candidate: &Value, published: &Value)
    -> Result<(), &'static str> {
    require_source_characters(source, candidate)?;
    let current = published["maps"].as_array().ok_or("pixel_room.world_invalid")?;
    for map in candidate["maps"].as_array().ok_or("pixel_room.world_invalid")? {
        match RoomMapOwner::parse(map)? {
            RoomMapOwner::Public => {},
            RoomMapOwner::NativePerson(owner) if owner.as_str() == source.owner_id => {},
            RoomMapOwner::ServerMember(_) if current.iter().any(|entry|
                entry["id"] == map["id"] && entry["ownership"] == map["ownership"]) => {},
            _ => return Err("pixel_room.owner_mismatch"),
        }
    }
    Ok(())
}
