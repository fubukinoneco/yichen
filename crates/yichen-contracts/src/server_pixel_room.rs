use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ServerRoleKind};

pub const SERVER_PIXEL_ROOM_SCHEMA_VERSION: u16 = 1;
pub const SERVER_PIXEL_ROOM_COLUMNS: u16 = 20;
pub const SERVER_PIXEL_ROOM_ROWS: u16 = 14;
pub const SERVER_PIXEL_ROOM_MAX_DOCUMENT_BYTES: usize = 56 * 1024;
pub const SERVER_PIXEL_ROOM_MAX_FURNITURE: usize = 96;
pub const SERVER_PIXEL_ROOM_MAX_ACTIONS_PER_FURNITURE: usize = 8;
pub const SERVER_PIXEL_ROOM_MAX_CONTENT_TEXT_CHARS: usize = 4_096;
pub const SERVER_PIXEL_ROOM_MAX_CONTENTS_PAGE_SIZE: u32 = 32;
pub const SERVER_PIXEL_ROOM_MAX_PRESENCE_PAGE_SIZE: u32 = 128;
pub const SERVER_PIXEL_ROOM_MIN_PRESENCE_TTL_MS: u64 = 10_000;
pub const SERVER_PIXEL_ROOM_MAX_PRESENCE_TTL_MS: u64 = 5 * 60 * 1_000;
pub const SERVER_PIXEL_ROOM_ASSET_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const SERVER_PIXEL_ROOM_IMAGE_ASSET_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES: usize = 45 * 1024;
pub const SERVER_PIXEL_ROOM_ASSET_UPLOAD_MAX_CHUNKS: u32 = 729;
pub const SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES: u32 = 64 * 1024;
pub const SERVER_PIXEL_ROOM_WORLD_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES: usize = 32 * 1024;
pub const SERVER_PIXEL_ROOM_WORLD_MAX_PARTS: u16 = 128;
pub const SERVER_PIXEL_ROOM_WORLD_MAX_PRESENCE_TTL_MS: u64 = 10 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomWorldChannel {
    Draft,
    Published,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomWorldSaveMode {
    Draft,
    Publish,
    Shared,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomWorldReadRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub channel: ServerPixelRoomWorldChannel,
    pub byte_offset: u32,
    pub max_bytes: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_source_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerPixelRoomWorldReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_now(self.now_unix_ms)?;
        if self.max_bytes == 0 || self.max_bytes as usize > SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES {
            return Err(ContractValidationError::new("max_bytes", "must fit one world fragment"));
        }
        if self.byte_offset as usize > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES {
            return Err(ContractValidationError::new("byte_offset", "must fit the bounded world"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerPixelRoomPublishedSource {
    pub owner_person_id: String,
    pub personal_workspace_id: String,
    pub owner_member_id: String,
    pub framework_actor_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerPixelRoomWorldReadRange {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_revision: u64,
    pub source_channel: ServerPixelRoomWorldChannel,
    pub fragment: String,
    pub next_byte_offset: Option<u32>,
    pub total_byte_length: u32,
    pub current_member_id: String,
    pub current_member_display_name: String,
    pub role_kind: ServerRoleKind,
    /// Absent only on the retired independent server-world store path.
    #[serde(default)]
    pub published_source: Option<ServerPixelRoomPublishedSource>,
    /// Present only when the native source enforces expected map bindings at commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub map_write_binding: Option<crate::ServerPixelRoomMapWriteBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomWorldWritePartRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub upload_id: String,
    pub mode: ServerPixelRoomWorldSaveMode,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub part_index: u16,
    pub part_count: u16,
    pub total_byte_length: u32,
    pub fragment: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomWorldWritePartRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("upload_id", &self.upload_id, 32)?;
        if self.part_count == 0 || self.part_count > SERVER_PIXEL_ROOM_WORLD_MAX_PARTS || self.part_index >= self.part_count {
            return Err(ContractValidationError::new("part_index", "must describe a bounded ordered upload"));
        }
        if self.total_byte_length == 0 || self.total_byte_length as usize > SERVER_PIXEL_ROOM_WORLD_MAX_BYTES || self.fragment.is_empty() || self.fragment.len() > SERVER_PIXEL_ROOM_WORLD_FRAGMENT_MAX_BYTES {
            return Err(ContractValidationError::new("fragment", "must fit the world transfer bounds"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerPixelRoomWorldWriteProgress {
    pub upload_id: String,
    pub received_parts: u16,
    pub committed: bool,
    pub changed: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomWorldUploadAbortRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub upload_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}
impl ServerPixelRoomWorldUploadAbortRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("upload_id", &self.upload_id, 32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomWorldActorKind {
    Member,
    Beichen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomBeichenPlacementIntent {
    Initial,
    Command,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomWorldPose {
    Standing,
    Walking,
    Sitting,
    Lying,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomWorldDirection {
    Down,
    Left,
    Up,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomWorldCharacterAction {
    Idle,
    Walk,
    Sit,
    Lie,
    Work,
    #[serde(rename = "work-seated")]
    WorkSeated,
    Exercise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomWorldPoint {
    pub column: u16,
    pub row: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomWorldPresenceDraft {
    pub map_id: String,
    pub position: ServerPixelRoomWorldPoint,
    pub pose: ServerPixelRoomWorldPose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub direction: Option<ServerPixelRoomWorldDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub action: Option<ServerPixelRoomWorldCharacterAction>,
    pub status_text: String,
    pub furniture_instance_id: Option<String>,
    pub use_point_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ttl_ms: u64,
}

impl ServerPixelRoomWorldPresenceDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("map_id", &self.map_id, 128)?;
        if self.position.column >= 64 || self.position.row >= 64 {
            return Err(ContractValidationError::new("position", "must fit a world map"));
        }
        validate_visible_or_empty("status_text", &self.status_text, 80)?;
        if !(SERVER_PIXEL_ROOM_MIN_PRESENCE_TTL_MS..=SERVER_PIXEL_ROOM_WORLD_MAX_PRESENCE_TTL_MS).contains(&self.ttl_ms) {
            return Err(ContractValidationError::new("ttl_ms", "must fit the bounded presence lifetime"));
        }
        if self.furniture_instance_id.is_some() != self.use_point_id.is_some() {
            return Err(ContractValidationError::new("use_point_id", "must identify a furniture use point together"));
        }
        if let Some(id) = &self.furniture_instance_id { validate_identifier("furniture_instance_id", id, 128)?; }
        if let Some(id) = &self.use_point_id { validate_identifier("use_point_id", id, 128)?; }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomWorldPresenceUpdateRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub actor_kind: ServerPixelRoomWorldActorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub beichen_placement_intent: Option<ServerPixelRoomBeichenPlacementIntent>,
    pub view_id: String,
    pub presence: Option<ServerPixelRoomWorldPresenceDraft>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomWorldPresenceUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("view_id", &self.view_id, 32)?;
        if self.beichen_placement_intent.is_some()
            && self.actor_kind != ServerPixelRoomWorldActorKind::Beichen {
            return Err(ContractValidationError::new("beichen_placement_intent", "requires one's own Beichen actor"));
        }
        if let Some(presence) = &self.presence { presence.validate()?; }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerPixelRoomWorldPresence {
    pub actor_id: String,
    pub member_id: Option<String>,
    pub display_name: String,
    pub owner_label: String,
    pub map_id: String,
    pub position: ServerPixelRoomWorldPoint,
    pub pose: ServerPixelRoomWorldPose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub direction: Option<ServerPixelRoomWorldDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub action: Option<ServerPixelRoomWorldCharacterAction>,
    pub status_text: String,
    pub furniture_instance_id: Option<String>,
    pub use_point_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub appearance_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerPixelRoomWorldPresencePage {
    pub actors: Vec<ServerPixelRoomWorldPresence>,
    pub current_member_id: String,
    pub world_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional, type = "number"))]
    pub server_now_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub server_utc_offset_minutes: Option<i16>,
    pub server_beichen_activity: Option<ServerPixelRoomPresenceActivity>,
    pub server_beichen_status_text: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub server_beichen_updated_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ServerPixelRoomWorldPresenceUpdateResult {
    pub accepted: bool,
}

const STYLE_PACK_IDS: &[&str] = &["common", "modern", "european", "chinese", "japanese"];
const TILE_IDS: &[&str] = &[
    "void",
    "common.wood_floor",
    "common.stone_floor",
    "common.plaster_wall",
    "common.blue_rug",
    "modern.oak_floor",
    "modern.tile_floor",
    "modern.concrete_wall",
    "modern.geometric_rug",
    "european.parquet_floor",
    "european.marble_floor",
    "european.panel_wall",
    "european.royal_rug",
    "chinese.dark_wood_floor",
    "chinese.stone_floor",
    "chinese.screen_wall",
    "chinese.red_rug",
    "japanese.tatami",
    "japanese.wood_floor",
    "japanese.shoji_wall",
    "japanese.indigo_rug",
];
const FURNITURE_TEMPLATE_IDS: &[&str] = &[
    "common.bookshelf",
    "common.writing_desk",
    "common.sofa",
    "common.tea_table",
    "common.bed",
    "common.easel",
    "modern.tv_console",
    "modern.computer_desk",
    "modern.sectional_sofa",
    "modern.floor_lamp",
    "modern.potted_plant",
    "modern.storage_cabinet",
    "european.fireplace",
    "european.chaise",
    "european.grandfather_clock",
    "european.standing_mirror",
    "european.candelabra_table",
    "european.ornate_bookcase",
    "chinese.folding_screen",
    "chinese.guqin_table",
    "chinese.drum_stool",
    "chinese.porcelain_display",
    "chinese.tea_cabinet",
    "chinese.daybed",
    "japanese.chabudai",
    "japanese.zabuton",
    "japanese.futon",
    "japanese.shoji_lamp",
    "japanese.tansu",
    "japanese.bonsai",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomSessionRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_policy_generation: u64,
}

impl ServerPixelRoomSessionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("session_id", &self.session_id, 32)?;
        validate_lower_hex("member_id", &self.member_id, 32)?;
        if self.session_policy_generation == 0 {
            return Err(ContractValidationError::new(
                "session_policy_generation",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomFurnitureActionTrigger {
    ActorAction,
    OpenContent,
    BubbleOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomActorAction {
    Idle,
    Rest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomFurnitureAction {
    pub action_name: String,
    pub trigger: ServerPixelRoomFurnitureActionTrigger,
    pub actor_action: ServerPixelRoomActorAction,
    pub bubble_text: Option<String>,
}

impl ServerPixelRoomFurnitureAction {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("action_name", &self.action_name, 40)?;
        if let Some(text) = &self.bubble_text {
            validate_visible("bubble_text", text, 80)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomTile {
    pub tile_id: String,
    pub passable_override: Option<bool>,
}

impl ServerPixelRoomTile {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_whitelisted("tile_id", &self.tile_id, TILE_IDS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomGridPoint {
    pub column: u16,
    pub row: u16,
}

impl ServerPixelRoomGridPoint {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.column >= SERVER_PIXEL_ROOM_COLUMNS || self.row >= SERVER_PIXEL_ROOM_ROWS {
            return Err(ContractValidationError::new(
                "position",
                "must fit the room grid",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomFurniturePlacement {
    pub instance_id: String,
    pub template_id: String,
    pub position: ServerPixelRoomGridPoint,
    pub rotation: u16,
    pub passable_override: Option<bool>,
    pub actions: Vec<ServerPixelRoomFurnitureAction>,
}

impl ServerPixelRoomFurniturePlacement {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("instance_id", &self.instance_id, 128)?;
        validate_whitelisted("template_id", &self.template_id, FURNITURE_TEMPLATE_IDS)?;
        self.position.validate()?;
        if !matches!(self.rotation, 0 | 90 | 180 | 270) {
            return Err(ContractValidationError::new(
                "rotation",
                "must be 0, 90, 180, or 270",
            ));
        }
        if self.actions.len() > SERVER_PIXEL_ROOM_MAX_ACTIONS_PER_FURNITURE {
            return Err(ContractValidationError::new(
                "actions",
                "contains too many actions",
            ));
        }
        for action in &self.actions {
            action.validate()?;
        }
        Ok(())
    }
}

/// Server-authoritative structural document. Furniture content deliberately is
/// not part of a placement; it lives in member-owned slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomDocument {
    pub schema_version: u16,
    pub name: String,
    pub style_pack_id: String,
    pub columns: u16,
    pub rows: u16,
    pub tiles: Vec<ServerPixelRoomTile>,
    pub furniture: Vec<ServerPixelRoomFurniturePlacement>,
}

impl ServerPixelRoomDocument {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_PIXEL_ROOM_SCHEMA_VERSION
            || self.columns != SERVER_PIXEL_ROOM_COLUMNS
            || self.rows != SERVER_PIXEL_ROOM_ROWS
        {
            return Err(ContractValidationError::new(
                "schema_version",
                "does not describe the supported room grid",
            ));
        }
        validate_visible("name", &self.name, 64)?;
        validate_whitelisted("style_pack_id", &self.style_pack_id, STYLE_PACK_IDS)?;
        if self.tiles.len() != usize::from(SERVER_PIXEL_ROOM_COLUMNS * SERVER_PIXEL_ROOM_ROWS) {
            return Err(ContractValidationError::new(
                "tiles",
                "must contain one tile per grid cell",
            ));
        }
        for tile in &self.tiles {
            tile.validate()?;
        }
        if self.furniture.len() > SERVER_PIXEL_ROOM_MAX_FURNITURE {
            return Err(ContractValidationError::new(
                "furniture",
                "contains too many placements",
            ));
        }
        let mut instances = BTreeSet::new();
        for placement in &self.furniture {
            placement.validate()?;
            if !instances.insert(&placement.instance_id) {
                return Err(ContractValidationError::new(
                    "instance_id",
                    "must be unique within a room",
                ));
            }
        }
        let encoded = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("document", "cannot be serialized"))?;
        if encoded.len() > SERVER_PIXEL_ROOM_MAX_DOCUMENT_BYTES {
            return Err(ContractValidationError::new(
                "document",
                "exceeds the document byte limit",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomContentState {
    Visible,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerPixelRoomContentPayload {
    Text {
        text: String,
    },
    Web {
        url: String,
        title: String,
    },
    Image {
        asset_id: String,
        display_name: String,
    },
    Audio {
        asset_id: String,
        display_name: String,
    },
    Video {
        asset_id: String,
        display_name: String,
    },
}

impl ServerPixelRoomContentPayload {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Text { text } => validate_content_text("text", text),
            Self::Web { url, title } => {
                validate_http_url("url", url)?;
                validate_visible("title", title, 128)
            }
            Self::Image {
                asset_id,
                display_name,
            }
            | Self::Audio {
                asset_id,
                display_name,
            }
            | Self::Video {
                asset_id,
                display_name,
            } => {
                validate_lower_hex("asset_id", asset_id, 32)?;
                validate_visible("display_name", display_name, 128)
            }
        }
    }

    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::Web { .. } => "web",
            Self::Image { .. } => "image",
            Self::Audio { .. } => "audio",
            Self::Video { .. } => "video",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomDocumentRecord {
    pub document: ServerPixelRoomDocument,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub updated_by_member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomPermissions {
    pub can_read: bool,
    pub can_use_furniture: bool,
    pub can_update_presence: bool,
    pub can_upload_assets: bool,
    pub can_edit_structure: bool,
    pub can_moderate: bool,
}

impl ServerPixelRoomPermissions {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !self.can_read
            || !self.can_use_furniture
            || !self.can_update_presence
            || !self.can_upload_assets
            || self.can_edit_structure != self.can_moderate
        {
            return Err(ContractValidationError::new(
                "permissions",
                "does not match an active server pixel-room role",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomDocumentView {
    pub document_record: ServerPixelRoomDocumentRecord,
    pub permissions: ServerPixelRoomPermissions,
    pub current_member_id: String,
}

impl ServerPixelRoomDocumentView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.document_record.validate()?;
        self.permissions.validate()?;
        validate_lower_hex("current_member_id", &self.current_member_id, 32)
    }
}

impl ServerPixelRoomDocumentRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.document.validate()?;
        if self.revision == 0 || self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "revision",
                "revision and update time must be non-zero",
            ));
        }
        validate_lower_hex("updated_by_member_id", &self.updated_by_member_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomFurnitureContent {
    pub content_id: String,
    pub furniture_instance_id: String,
    pub slot_key: String,
    pub owner_member_id: String,
    pub owner_display_name: String,
    pub owner_role_id: String,
    pub owner_role_kind: ServerRoleKind,
    pub payload: ServerPixelRoomContentPayload,
    pub state: ServerPixelRoomContentState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub read_by_self: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomFurnitureContent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("content_id", &self.content_id, 32)?;
        validate_identifier("furniture_instance_id", &self.furniture_instance_id, 128)?;
        if self.slot_key != "primary" {
            return Err(ContractValidationError::new(
                "slot_key",
                "must be the primary member slot",
            ));
        }
        validate_lower_hex("owner_member_id", &self.owner_member_id, 32)?;
        validate_visible("owner_display_name", &self.owner_display_name, 128)?;
        validate_role_id("owner_role_id", &self.owner_role_id)?;
        self.payload.validate()?;
        if self.revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "revision",
                "content revision and timestamps are invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomPresenceActivity {
    Idle,
    Moving,
    Status,
    Furniture,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomPresenceDraft {
    pub position: ServerPixelRoomGridPoint,
    pub activity: ServerPixelRoomPresenceActivity,
    pub furniture_instance_id: Option<String>,
    pub status_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ttl_ms: u64,
}

impl ServerPixelRoomPresenceDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.position.validate()?;
        validate_visible_or_empty("status_text", &self.status_text, 80)?;
        if !(SERVER_PIXEL_ROOM_MIN_PRESENCE_TTL_MS..=SERVER_PIXEL_ROOM_MAX_PRESENCE_TTL_MS)
            .contains(&self.ttl_ms)
        {
            return Err(ContractValidationError::new(
                "ttl_ms",
                "must fit the bounded presence lifetime",
            ));
        }
        let uses_furniture = self.activity == ServerPixelRoomPresenceActivity::Furniture;
        if uses_furniture != self.furniture_instance_id.is_some() {
            return Err(ContractValidationError::new(
                "furniture_instance_id",
                "must be present only for furniture activity",
            ));
        }
        if let Some(instance_id) = &self.furniture_instance_id {
            validate_identifier("furniture_instance_id", instance_id, 128)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomPresence {
    pub actor_id: String,
    pub member_id: Option<String>,
    pub display_name: String,
    pub role_id: Option<String>,
    pub role_kind: Option<ServerRoleKind>,
    pub position: ServerPixelRoomGridPoint,
    pub activity: ServerPixelRoomPresenceActivity,
    pub furniture_instance_id: Option<String>,
    pub status_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: Option<u64>,
}

impl ServerPixelRoomPresence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("actor_id", &self.actor_id, 128)?;
        validate_visible("display_name", &self.display_name, 128)?;
        self.position.validate()?;
        validate_visible_or_empty("status_text", &self.status_text, 80)?;
        if let Some(member_id) = &self.member_id {
            validate_lower_hex("member_id", member_id, 32)?;
            let role_id = self.role_id.as_ref().ok_or_else(|| {
                ContractValidationError::new("role_id", "is required for a member actor")
            })?;
            validate_role_id("role_id", role_id)?;
            if self.role_kind.is_none() || self.expires_at_unix_ms.is_none() {
                return Err(ContractValidationError::new(
                    "role_kind",
                    "member actors require role and expiry metadata",
                ));
            }
        } else if self.role_id.is_some()
            || self.role_kind.is_some()
            || self.expires_at_unix_ms.is_some()
        {
            return Err(ContractValidationError::new(
                "member_id",
                "system actors cannot carry member session metadata",
            ));
        }
        if self.updated_at_unix_ms == 0
            || self
                .expires_at_unix_ms
                .is_some_and(|expires| expires <= self.updated_at_unix_ms)
        {
            return Err(ContractValidationError::new(
                "updated_at_unix_ms",
                "presence timestamps are invalid",
            ));
        }
        let uses_furniture = self.activity == ServerPixelRoomPresenceActivity::Furniture;
        if uses_furniture != self.furniture_instance_id.is_some() {
            return Err(ContractValidationError::new(
                "furniture_instance_id",
                "must be present only for furniture activity",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomSnapshot {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
    pub document: ServerPixelRoomDocumentRecord,
    pub contents: Vec<ServerPixelRoomFurnitureContent>,
    pub next_after_content_id: Option<String>,
    pub presences: Vec<ServerPixelRoomPresence>,
    pub permissions: ServerPixelRoomPermissions,
    pub current_member_id: String,
}

impl ServerPixelRoomSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.document.validate()?;
        validate_contents_page(&self.contents, self.next_after_content_id.as_deref())?;
        if self.presences.len() > SERVER_PIXEL_ROOM_MAX_PRESENCE_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "presences",
                "contains too many actors",
            ));
        }
        for presence in &self.presences {
            presence.validate()?;
        }
        self.permissions.validate()?;
        validate_lower_hex("current_member_id", &self.current_member_id, 32)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomPresencePage {
    pub presences: Vec<ServerPixelRoomPresence>,
    pub current_member_id: String,
}

impl ServerPixelRoomPresencePage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.presences.len() > SERVER_PIXEL_ROOM_MAX_PRESENCE_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "presences",
                "contains too many actors",
            ));
        }
        for presence in &self.presences {
            presence.validate()?;
        }
        validate_lower_hex("current_member_id", &self.current_member_id, 32)
    }
}

macro_rules! read_request {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
        #[cfg_attr(feature = "typescript", ts(export))]
        #[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
        pub struct $name {
            pub session: ServerPixelRoomSessionRequest,
            #[cfg_attr(feature = "typescript", ts(type = "number"))]
            pub now_unix_ms: u64,
        }

        impl $name {
            pub fn validate(&self) -> Result<(), ContractValidationError> {
                self.session.validate()?;
                validate_now(self.now_unix_ms)
            }
        }
    };
}

read_request!(ServerPixelRoomSnapshotRequest);
read_request!(ServerPixelRoomDocumentGetRequest);
read_request!(ServerPixelRoomPresenceListRequest);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomContentsListRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub after_content_id: Option<String>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerPixelRoomContentsListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        if let Some(content_id) = &self.after_content_id {
            validate_lower_hex("after_content_id", content_id, 32)?;
        }
        if self.limit == 0 || self.limit > SERVER_PIXEL_ROOM_MAX_CONTENTS_PAGE_SIZE {
            return Err(ContractValidationError::new(
                "limit",
                "must fit the contents page limit",
            ));
        }
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomContentsPage {
    pub contents: Vec<ServerPixelRoomFurnitureContent>,
    pub next_after_content_id: Option<String>,
}

impl ServerPixelRoomContentsPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contents_page(&self.contents, self.next_after_content_id.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomDocumentUpdateRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub document: ServerPixelRoomDocument,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomDocumentUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        if self.expected_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be non-zero",
            ));
        }
        self.document.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomDocumentUpdateResult {
    pub document: ServerPixelRoomDocumentRecord,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomContentUpsertRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub furniture_instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: Option<u64>,
    pub payload: ServerPixelRoomContentPayload,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomContentUpsertRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_identifier("furniture_instance_id", &self.furniture_instance_id, 128)?;
        if self.expected_revision == Some(0) {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be non-zero when present",
            ));
        }
        self.payload.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomContentMutationResult {
    pub content: ServerPixelRoomFurnitureContent,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomContentDeleteRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub content_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomContentDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("content_id", &self.content_id, 32)?;
        validate_expected_revision(self.expected_revision)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomReadUpdateRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub content_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub content_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomReadUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("content_id", &self.content_id, 32)?;
        validate_expected_revision(self.content_revision)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomReadUpdateResult {
    pub content_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub read_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomPresenceUpdateRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub presence: Option<ServerPixelRoomPresenceDraft>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomPresenceUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        if let Some(presence) = &self.presence {
            presence.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomPresenceUpdateResult {
    pub presence: Option<ServerPixelRoomPresence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomContentModerateRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub content_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub state: ServerPixelRoomContentState,
    pub reason: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomAssetPurpose {
    Content,
    Material,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomAssetKind {
    Image,
    Audio,
    Video,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerPixelRoomAssetState {
    Pending,
    Ready,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetMetadata {
    pub asset_id: String,
    pub owner_member_id: String,
    pub purpose: ServerPixelRoomAssetPurpose,
    pub asset_kind: ServerPixelRoomAssetKind,
    pub mime_type: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub sha256: String,
    pub state: ServerPixelRoomAssetState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomAssetMetadata {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("asset_id", &self.asset_id, 32)?;
        validate_lower_hex("owner_member_id", &self.owner_member_id, 32)?;
        validate_asset_mime(self.asset_kind, &self.mime_type)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.byte_length == 0
            || self.byte_length > SERVER_PIXEL_ROOM_ASSET_MAX_BYTES
            || (self.asset_kind == ServerPixelRoomAssetKind::Image
                && self.byte_length > SERVER_PIXEL_ROOM_IMAGE_ASSET_MAX_BYTES)
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "byte_length",
                "asset size or timestamps are invalid",
            ));
        }
        validate_lower_hex("sha256", &self.sha256, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetUploadBeginRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub purpose: ServerPixelRoomAssetPurpose,
    pub asset_kind: ServerPixelRoomAssetKind,
    pub mime_type: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomAssetUploadBeginRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_asset_mime(self.asset_kind, &self.mime_type)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if self.byte_length == 0
            || self.byte_length > SERVER_PIXEL_ROOM_ASSET_MAX_BYTES
            || (self.asset_kind == ServerPixelRoomAssetKind::Image
                && self.byte_length > SERVER_PIXEL_ROOM_IMAGE_ASSET_MAX_BYTES)
        {
            return Err(ContractValidationError::new(
                "byte_length",
                "must fit the server asset size limit",
            ));
        }
        validate_lower_hex("sha256", &self.sha256, 64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetUploadSession {
    pub upload_id: String,
    pub asset: ServerPixelRoomAssetMetadata,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub received_byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl ServerPixelRoomAssetUploadSession {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("upload_id", &self.upload_id, 32)?;
        self.asset.validate()?;
        if self.received_byte_length > self.asset.byte_length
            || self.expires_at_unix_ms <= self.asset.created_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "received_byte_length",
                "upload progress or expiry is invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetUploadChunkRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub upload_id: String,
    pub chunk_index: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_offset: u64,
    pub chunk_base64: String,
    pub chunk_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomAssetUploadChunkRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("upload_id", &self.upload_id, 32)?;
        validate_lower_hex("chunk_sha256", &self.chunk_sha256, 64)?;
        if self.chunk_base64.is_empty()
            || self.chunk_base64.len() > SERVER_PIXEL_ROOM_ASSET_UPLOAD_CHUNK_MAX_BYTES * 4 / 3 + 4
            || self.chunk_index >= SERVER_PIXEL_ROOM_ASSET_UPLOAD_MAX_CHUNKS
            || self.byte_offset >= SERVER_PIXEL_ROOM_ASSET_MAX_BYTES
            || !is_unpadded_base64url(&self.chunk_base64)
        {
            return Err(ContractValidationError::new(
                "chunk_base64",
                "must contain one bounded unpadded base64url chunk",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetUploadProgress {
    pub upload_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub received_byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_byte_length: u64,
}

impl ServerPixelRoomAssetUploadProgress {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("upload_id", &self.upload_id, 32)?;
        if self.expected_byte_length == 0 || self.received_byte_length > self.expected_byte_length {
            return Err(ContractValidationError::new(
                "received_byte_length",
                "upload progress is invalid",
            ));
        }
        Ok(())
    }
}

macro_rules! asset_upload_mutation_request {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
        #[cfg_attr(feature = "typescript", ts(export))]
        #[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
        pub struct $name {
            pub session: ServerPixelRoomSessionRequest,
            pub mutation_id: String,
            pub upload_id: String,
            #[cfg_attr(feature = "typescript", ts(type = "number"))]
            pub updated_at_unix_ms: u64,
        }

        impl $name {
            pub fn validate(&self) -> Result<(), ContractValidationError> {
                validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
                validate_lower_hex("upload_id", &self.upload_id, 32)
            }
        }
    };
}

asset_upload_mutation_request!(ServerPixelRoomAssetUploadCommitRequest);
asset_upload_mutation_request!(ServerPixelRoomAssetUploadAbortRequest);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetDescribeRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub asset_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerPixelRoomAssetDescribeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("asset_id", &self.asset_id, 32)?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetReadRangeRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub asset_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_offset: u64,
    pub max_bytes: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerPixelRoomAssetReadRangeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("asset_id", &self.asset_id, 32)?;
        if self.max_bytes == 0 || self.max_bytes > SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES {
            return Err(ContractValidationError::new(
                "max_bytes",
                "must fit one in-memory asset range",
            ));
        }
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetReadRange {
    pub asset_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_offset: u64,
    pub bytes_base64: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub next_byte_offset: u64,
    pub eof: bool,
}

impl ServerPixelRoomAssetReadRange {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("asset_id", &self.asset_id, 32)?;
        if self.bytes_base64.len()
            > SERVER_PIXEL_ROOM_ASSET_READ_RANGE_MAX_BYTES as usize * 4 / 3 + 4
            || !is_unpadded_base64url(&self.bytes_base64)
            || self.next_byte_offset < self.byte_offset
        {
            return Err(ContractValidationError::new(
                "bytes_base64",
                "asset range encoding or cursor is invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerPixelRoomAssetDeleteRequest {
    pub session: ServerPixelRoomSessionRequest,
    pub mutation_id: String,
    pub asset_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerPixelRoomAssetDeleteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("asset_id", &self.asset_id, 32)
    }
}

fn validate_asset_mime(
    kind: ServerPixelRoomAssetKind,
    mime_type: &str,
) -> Result<(), ContractValidationError> {
    let allowed = match kind {
        ServerPixelRoomAssetKind::Image => {
            matches!(
                mime_type,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            )
        }
        ServerPixelRoomAssetKind::Audio => {
            matches!(
                mime_type,
                "audio/mpeg" | "audio/ogg" | "audio/wav" | "audio/mp4"
            )
        }
        ServerPixelRoomAssetKind::Video => {
            matches!(mime_type, "video/mp4" | "video/webm" | "video/quicktime")
        }
    };
    if allowed {
        Ok(())
    } else {
        Err(ContractValidationError::new(
            "mime_type",
            "is not allowed for the declared asset kind",
        ))
    }
}

impl ServerPixelRoomContentModerateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mutation(&self.session, &self.mutation_id, self.updated_at_unix_ms)?;
        validate_lower_hex("content_id", &self.content_id, 32)?;
        validate_expected_revision(self.expected_revision)?;
        if let Some(reason) = &self.reason {
            validate_visible("reason", reason, 256)?;
        }
        Ok(())
    }
}

fn validate_contents_page(
    contents: &[ServerPixelRoomFurnitureContent],
    next: Option<&str>,
) -> Result<(), ContractValidationError> {
    if contents.len() > SERVER_PIXEL_ROOM_MAX_CONTENTS_PAGE_SIZE as usize {
        return Err(ContractValidationError::new(
            "contents",
            "contains too many content records",
        ));
    }
    for content in contents {
        content.validate()?;
    }
    if let Some(next) = next {
        validate_lower_hex("next_after_content_id", next, 32)?;
    }
    Ok(())
}

fn validate_mutation(
    session: &ServerPixelRoomSessionRequest,
    mutation_id: &str,
    now_unix_ms: u64,
) -> Result<(), ContractValidationError> {
    session.validate()?;
    validate_lower_hex("mutation_id", mutation_id, 32)?;
    validate_now(now_unix_ms)
}

fn validate_expected_revision(value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        Err(ContractValidationError::new(
            "expected_revision",
            "must be non-zero",
        ))
    } else {
        Ok(())
    }
}

fn validate_now(value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        Err(ContractValidationError::new(
            "now_unix_ms",
            "must be non-zero",
        ))
    } else {
        Ok(())
    }
}

fn validate_http_url(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    let authority_and_path = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"));
    let authority = authority_and_path
        .unwrap_or_default()
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if value.len() > 2_048
        || authority.is_empty()
        || authority.contains('@')
        || value.chars().any(char::is_control)
        || value.contains(char::is_whitespace)
    {
        return Err(ContractValidationError::new(
            field,
            "must be a bounded HTTP or HTTPS URL",
        ));
    }
    Ok(())
}

fn is_unpadded_base64url(value: &str) -> bool {
    value.len() % 4 != 1
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn validate_content_text(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.chars().count() > SERVER_PIXEL_ROOM_MAX_CONTENT_TEXT_CHARS
        || value.len() > SERVER_PIXEL_ROOM_MAX_CONTENT_TEXT_CHARS * 4
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ContractValidationError::new(
            field,
            "must be bounded displayable text",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            field,
            "must be bounded visible text",
        ));
    }
    Ok(())
}

fn validate_visible_or_empty(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.chars().count() > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must be bounded visible text",
        ));
    }
    Ok(())
}

fn validate_role_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ContractValidationError::new(
            field,
            "must be a role identifier",
        ));
    }
    Ok(())
}

fn validate_identifier(
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max_len
        || !value.is_ascii()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(ContractValidationError::new(
            field,
            "must be a bounded identifier",
        ));
    }
    Ok(())
}

fn validate_whitelisted(
    field: &'static str,
    value: &str,
    allowed: &[&str],
) -> Result<(), ContractValidationError> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(ContractValidationError::new(
            field,
            "is not in the supported catalog",
        ))
    }
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must be non-zero lowercase hexadecimal",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_room_world_presence_extensions_are_optional_and_never_accept_speech() {
        let legacy = serde_json::json!({"map_id":"home","position":{"column":2,"row":3},"pose":"standing","status_text":"","furniture_instance_id":null,"use_point_id":null,"ttl_ms":600_000});
        let mut draft: ServerPixelRoomWorldPresenceDraft =
            serde_json::from_value(legacy.clone()).expect("old viewer compatibility");
        assert_eq!(draft.direction, None);
        assert_eq!(draft.action, None);
        draft.direction = Some(ServerPixelRoomWorldDirection::Left);
        draft.action = Some(ServerPixelRoomWorldCharacterAction::WorkSeated);
        let encoded = serde_json::to_value(&draft).expect("directional state");
        assert_eq!(encoded["direction"], "left");
        assert_eq!(encoded["action"], "work-seated");
        draft.validate().expect("bounded presence");
        let mut unsafe_state = legacy;
        unsafe_state["speech"] = serde_json::json!("private conversation");
        assert!(serde_json::from_value::<ServerPixelRoomWorldPresenceDraft>(unsafe_state).is_err());
        let mut invalid = encoded;
        invalid["action"] = serde_json::json!("execute-tool");
        assert!(serde_json::from_value::<ServerPixelRoomWorldPresenceDraft>(invalid).is_err());
    }

    #[test]
    fn structural_document_rejects_embedded_content() {
        let mut value = serde_json::to_value(default_document()).expect("document json");
        value["furniture"][0]["content"] = serde_json::json!({"kind": "text", "text": "x"});
        assert!(serde_json::from_value::<ServerPixelRoomDocument>(value).is_err());
    }

    #[test]
    fn content_urls_are_http_only() {
        let payload = ServerPixelRoomContentPayload::Web {
            url: "file:///secret".to_owned(),
            title: "secret".to_owned(),
        };
        assert!(payload.validate().is_err());
        for url in ["http://", "https:///path", "https://user@example.com/path"] {
            let payload = ServerPixelRoomContentPayload::Web {
                url: url.to_owned(),
                title: "invalid".to_owned(),
            };
            assert!(payload.validate().is_err(), "accepted {url}");
        }
    }

    #[test]
    fn asset_contracts_bound_mime_size_and_unpadded_chunks() {
        let session = ServerPixelRoomSessionRequest {
            workspace_id: "11".repeat(16),
            session_id: "22".repeat(16),
            member_id: "33".repeat(16),
            session_policy_generation: 1,
        };
        let valid = ServerPixelRoomAssetUploadBeginRequest {
            session: session.clone(),
            mutation_id: "44".repeat(16),
            purpose: ServerPixelRoomAssetPurpose::Content,
            asset_kind: ServerPixelRoomAssetKind::Image,
            mime_type: "image/png".to_owned(),
            display_name: "room.png".to_owned(),
            byte_length: 1_024,
            sha256: "55".repeat(32),
            updated_at_unix_ms: 1,
        };
        valid.validate().expect("bounded image upload");
        assert!(
            ServerPixelRoomAssetUploadBeginRequest {
                mime_type: "video/mp4".to_owned(),
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            ServerPixelRoomAssetUploadBeginRequest {
                byte_length: SERVER_PIXEL_ROOM_IMAGE_ASSET_MAX_BYTES + 1,
                ..valid
            }
            .validate()
            .is_err()
        );

        let chunk = ServerPixelRoomAssetUploadChunkRequest {
            session,
            mutation_id: "66".repeat(16),
            upload_id: "77".repeat(16),
            chunk_index: 0,
            byte_offset: 0,
            chunk_base64: "AQID".to_owned(),
            chunk_sha256: "88".repeat(32),
            updated_at_unix_ms: 1,
        };
        chunk.validate().expect("unpadded base64url chunk");
        assert!(
            ServerPixelRoomAssetUploadChunkRequest {
                chunk_base64: "AQI=".to_owned(),
                ..chunk.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            ServerPixelRoomAssetUploadChunkRequest {
                chunk_index: SERVER_PIXEL_ROOM_ASSET_UPLOAD_MAX_CHUNKS,
                ..chunk
            }
            .validate()
            .is_err()
        );
    }

    fn default_document() -> ServerPixelRoomDocument {
        ServerPixelRoomDocument {
            schema_version: SERVER_PIXEL_ROOM_SCHEMA_VERSION,
            name: "Pixel room".to_owned(),
            style_pack_id: "common".to_owned(),
            columns: SERVER_PIXEL_ROOM_COLUMNS,
            rows: SERVER_PIXEL_ROOM_ROWS,
            tiles: (0..usize::from(SERVER_PIXEL_ROOM_COLUMNS * SERVER_PIXEL_ROOM_ROWS))
                .map(|_| ServerPixelRoomTile {
                    tile_id: "common.wood_floor".to_owned(),
                    passable_override: None,
                })
                .collect(),
            furniture: vec![ServerPixelRoomFurniturePlacement {
                instance_id: "room-bookshelf".to_owned(),
                template_id: "common.bookshelf".to_owned(),
                position: ServerPixelRoomGridPoint { column: 3, row: 3 },
                rotation: 0,
                passable_override: None,
                actions: Vec::new(),
            }],
        }
    }
}
