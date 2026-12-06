use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

#[path = "server_conversation_groups.rs"]
mod groups;
pub use groups::*;

#[path = "server_conversation_guest_relay.rs"]
mod guest_relay;
pub use guest_relay::*;

#[path = "server_conversation_receipts.rs"]
mod receipts;
pub use receipts::*;

pub const SERVER_CONVERSATION_SCHEMA_VERSION: u16 = 1;
pub const SERVER_CONVERSATION_MAX_BODY_CHARS: usize = 4_000;
pub const SERVER_CONVERSATION_MAX_BODY_BYTES: usize = 16_000;
pub const SERVER_CONVERSATION_MAX_PREVIEW_CHARS: usize = 240;
pub const SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE: u32 = 100;
pub const SERVER_CONVERSATION_MAX_THREAD_PAGE_SIZE: u32 = 64;
pub const SERVER_CONVERSATION_MAX_MESSAGE_PAGE_SIZE: u32 = 100;
pub const SERVER_CONVERSATION_MAX_PRESENCE_CHARS: usize = 80;
pub const SERVER_CONVERSATION_MIN_PRESENCE_TTL_MS: u64 = 10_000;
pub const SERVER_CONVERSATION_MAX_PRESENCE_TTL_MS: u64 = 5 * 60 * 1_000;
pub const SERVER_CONVERSATION_PIXEL_ROOM_MIN_X_PER_MILLE: u16 = 70;
pub const SERVER_CONVERSATION_PIXEL_ROOM_MAX_X_PER_MILLE: u16 = 930;
pub const SERVER_CONVERSATION_PIXEL_ROOM_MIN_Y_PER_MILLE: u16 = 480;
pub const SERVER_CONVERSATION_PIXEL_ROOM_MAX_Y_PER_MILLE: u16 = 840;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationSessionRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_policy_generation: u64,
}

impl ServerConversationSessionRequest {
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
pub enum ServerConversationThreadKind {
    PublicRoom,
    Direct,
    Group,
}

/// Defines which public-room messages an active workspace member may read.
///
/// Version 1 deliberately exposes a single policy so that new and reactivated
/// members receive the complete public-room history. Adding a different policy
/// requires a new enum variant and an explicit server-side access rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationPublicHistoryVisibility {
    AllActiveMembers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationPresenceState {
    Available,
    Focusing,
    Busy,
    Away,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationPixelRoomActivity {
    Moving,
    Status,
    Furniture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationPixelRoomFurnitureId {
    Bookshelf,
    Desk,
    Sofa,
    TeaTable,
}

/// A bounded room projection authenticated as part of the publishing member's
/// server session. Coordinates use per-mille integers to avoid accepting
/// non-finite JSON numbers while retaining the room's 0.1% movement precision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationPixelRoomProjection {
    pub x_per_mille: u16,
    pub y_per_mille: u16,
    pub activity: ServerConversationPixelRoomActivity,
    pub furniture_id: Option<ServerConversationPixelRoomFurnitureId>,
}

impl ServerConversationPixelRoomProjection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !(SERVER_CONVERSATION_PIXEL_ROOM_MIN_X_PER_MILLE
            ..=SERVER_CONVERSATION_PIXEL_ROOM_MAX_X_PER_MILLE)
            .contains(&self.x_per_mille)
        {
            return Err(ContractValidationError::new(
                "x_per_mille",
                "must fit the visible pixel-room width",
            ));
        }
        if !(SERVER_CONVERSATION_PIXEL_ROOM_MIN_Y_PER_MILLE
            ..=SERVER_CONVERSATION_PIXEL_ROOM_MAX_Y_PER_MILLE)
            .contains(&self.y_per_mille)
        {
            return Err(ContractValidationError::new(
                "y_per_mille",
                "must fit the visible pixel-room floor",
            ));
        }
        if matches!(
            self.activity,
            ServerConversationPixelRoomActivity::Furniture
        ) != self.furniture_id.is_some()
        {
            return Err(ContractValidationError::new(
                "furniture_id",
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
pub struct ServerConversationPresence {
    pub state: ServerConversationPresenceState,
    pub status_text: String,
    #[serde(default)]
    pub pixel_room: Option<ServerConversationPixelRoomProjection>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl ServerConversationPresence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible_or_empty(
            "status_text",
            &self.status_text,
            SERVER_CONVERSATION_MAX_PRESENCE_CHARS,
        )?;
        if let Some(pixel_room) = &self.pixel_room {
            pixel_room.validate()?;
        }
        let lifetime = self.expires_at_unix_ms.checked_sub(self.updated_at_unix_ms);
        if self.updated_at_unix_ms == 0
            || !lifetime.is_some_and(|value| {
                (SERVER_CONVERSATION_MIN_PRESENCE_TTL_MS..=SERVER_CONVERSATION_MAX_PRESENCE_TTL_MS)
                    .contains(&value)
            })
        {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must fit the bounded presence lifetime",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMember {
    pub member_id: String,
    pub display_name: String,
    pub role_id: String,
    pub role_label: String,
    pub is_self: bool,
    pub presence: Option<ServerConversationPresence>,
}

impl ServerConversationMember {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("member_id", &self.member_id, 32)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_role_id("role_id", &self.role_id)?;
        validate_visible("role_label", &self.role_label, 128)?;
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
pub struct ServerConversationDirectoryRequest {
    pub session: ServerConversationSessionRequest,
    pub after_member_id: Option<String>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationDirectoryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_optional_lower_hex("after_member_id", self.after_member_id.as_deref(), 32)?;
        validate_page_limit(
            "limit",
            self.limit,
            SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE,
        )?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationRosterRequest {
    pub session: ServerConversationSessionRequest,
    pub after_actor_id: Option<String>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationRosterRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_optional_lower_hex("after_actor_id",self.after_actor_id.as_deref(),32)?;
        validate_page_limit("limit",self.limit,SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE)?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationRosterAudience {
    OwnerHistory,
    CurrentProjection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerConversationRosterSource {
    Member { member_id: String, status: crate::ServerMemberStatus },
    GuestAi { owner_member_id: String, source_workspace_id: String, enabled: bool },
    NativeSoftware { source_ref: crate::PdiSoftwareSourceRefV1, accepting: bool, profile_revision: String },
    HostFramework { enabled: bool, profile_revision: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationRosterEntry {
    pub actor_id: String,
    pub display_name: String,
    pub is_self: bool,
    pub connection: Option<crate::PdiSourceConnectionObservationV1>,
    pub source: ServerConversationRosterSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationRosterPage {
    pub version: u16,
    pub server_id: String,
    pub workspace_id: String,
    pub audience: ServerConversationRosterAudience,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_now_unix_ms: u64,
    pub entries: Vec<ServerConversationRosterEntry>,
    pub next_after_actor_id: Option<String>,
}

impl ServerConversationRosterPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("server_id",&self.server_id,32)?;
        validate_lower_hex("workspace_id",&self.workspace_id,32)?;
        validate_now(self.source_now_unix_ms)?;
        if self.version != 1 || self.entries.len() > SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE as usize {
            return Err(ContractValidationError::new("roster","requires a bounded version-one Server roster"));
        }
        let mut previous: Option<&str> = None;
        for entry in &self.entries {
            validate_lower_hex("actor_id",&entry.actor_id,32)?;
            validate_visible("display_name",&entry.display_name,128)?;
            if previous.is_some_and(|previous| previous >= entry.actor_id.as_str()) {
                return Err(ContractValidationError::new("entries","requires sorted unique original actors"));
            }
            previous = Some(&entry.actor_id);
            if let Some(connection) = &entry.connection { connection.validate()?; }
            let current = match &entry.source {
                ServerConversationRosterSource::Member {member_id,status} => {
                    validate_lower_hex("member_id",member_id,32)?;
                    if member_id != &entry.actor_id {
                        return Err(ContractValidationError::new("member_id","must be the original member actor"));
                    }
                    *status == crate::ServerMemberStatus::Active
                }
                ServerConversationRosterSource::GuestAi {owner_member_id,source_workspace_id,enabled} => {
                    validate_lower_hex("owner_member_id",owner_member_id,32)?;
                    validate_lower_hex("source_workspace_id",source_workspace_id,32)?;
                    if entry.is_self { return Err(ContractValidationError::new("is_self","software is not a member")); }
                    *enabled
                }
                ServerConversationRosterSource::NativeSoftware {source_ref,accepting,profile_revision} => {
                    source_ref.validate()?;
                    validate_roster_revision(profile_revision)?;
                    if entry.is_self { return Err(ContractValidationError::new("is_self","software is not a member")); }
                    *accepting
                }
                ServerConversationRosterSource::HostFramework {enabled,profile_revision} => {
                    validate_roster_revision(profile_revision)?;
                    if entry.is_self { return Err(ContractValidationError::new("is_self","software is not a member")); }
                    *enabled
                }
            };
            if self.audience == ServerConversationRosterAudience::CurrentProjection && !current {
                return Err(ContractValidationError::new("audience","inactive history is owner-local only"));
            }
        }
        if self.next_after_actor_id.is_some()
            && self.next_after_actor_id.as_ref() != self.entries.last().map(|entry| &entry.actor_id) {
            return Err(ContractValidationError::new("next_after_actor_id","must bind the last original actor"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationDirectoryPage {
    pub members: Vec<ServerConversationMember>,
    pub next_after_member_id: Option<String>,
    pub public_history_visibility: ServerConversationPublicHistoryVisibility,
}

impl ServerConversationDirectoryPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.members.len() > SERVER_CONVERSATION_MAX_DIRECTORY_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "members",
                "must fit the directory page limit",
            ));
        }
        let mut previous: Option<&str> = None;
        for member in &self.members {
            member.validate()?;
            if previous.is_some_and(|value| value >= member.member_id.as_str()) {
                return Err(ContractValidationError::new(
                    "members",
                    "must be sorted by unique member identifiers",
                ));
            }
            previous = Some(&member.member_id);
        }
        validate_optional_lower_hex(
            "next_after_member_id",
            self.next_after_member_id.as_deref(),
            32,
        )?;
        if self.next_after_member_id.is_some() && self.members.is_empty() {
            return Err(ContractValidationError::new(
                "next_after_member_id",
                "requires a non-empty page",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationThreadSummary {
    pub thread_id: String,
    pub kind: ServerConversationThreadKind,
    pub display_name: String,
    pub peer_member_id: Option<String>,
    pub peer_role_id: Option<String>,
    pub peer_role_label: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub latest_thread_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub latest_workspace_event_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub last_read_thread_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unread_count: u64,
    pub last_message_preview: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerConversationThreadSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_visible("display_name", &self.display_name, 128)?;
        match self.kind {
            ServerConversationThreadKind::PublicRoom | ServerConversationThreadKind::Group => {
                if self.peer_member_id.is_some()
                    || self.peer_role_id.is_some()
                    || self.peer_role_label.is_some()
                {
                    return Err(ContractValidationError::new(
                        "peer_member_id",
                        "public rooms cannot expose a peer",
                    ));
                }
            }
            ServerConversationThreadKind::Direct => {
                validate_lower_hex(
                    "peer_member_id",
                    self.peer_member_id.as_deref().unwrap_or_default(),
                    32,
                )?;
                validate_role_id(
                    "peer_role_id",
                    self.peer_role_id.as_deref().unwrap_or_default(),
                )?;
                validate_visible(
                    "peer_role_label",
                    self.peer_role_label.as_deref().unwrap_or_default(),
                    128,
                )?;
            }
        }
        if self.last_read_thread_sequence > self.latest_thread_sequence
            || self.unread_count
                != self
                    .latest_thread_sequence
                    .saturating_sub(self.last_read_thread_sequence)
            || (self.latest_thread_sequence == 0) != (self.latest_workspace_event_sequence == 0)
            || self.updated_at_unix_ms == 0
        {
            return Err(ContractValidationError::new(
                "latest_thread_sequence",
                "contains an inconsistent thread cursor",
            ));
        }
        validate_visible_or_empty(
            "last_message_preview",
            &self.last_message_preview,
            SERVER_CONVERSATION_MAX_PREVIEW_CHARS,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationThreadListRequest {
    pub session: ServerConversationSessionRequest,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub snapshot_workspace_event_sequence: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub before_workspace_event_sequence: Option<u64>,
    pub before_thread_id: Option<String>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationThreadListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        if self.before_workspace_event_sequence.is_some() != self.before_thread_id.is_some() {
            return Err(ContractValidationError::new(
                "before_thread_id",
                "must be paired with the event cursor",
            ));
        }
        if self.before_thread_id.is_some() && self.snapshot_workspace_event_sequence.is_none() {
            return Err(ContractValidationError::new(
                "snapshot_workspace_event_sequence",
                "is required when continuing thread pagination",
            ));
        }
        validate_optional_lower_hex("before_thread_id", self.before_thread_id.as_deref(), 32)?;
        validate_page_limit(
            "limit",
            self.limit,
            SERVER_CONVERSATION_MAX_THREAD_PAGE_SIZE,
        )?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationThreadPage {
    pub threads: Vec<ServerConversationThreadSummary>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub snapshot_workspace_event_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_before_workspace_event_sequence: Option<u64>,
    pub next_before_thread_id: Option<String>,
}

impl ServerConversationThreadPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.threads.len() > SERVER_CONVERSATION_MAX_THREAD_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "threads",
                "must fit the thread page limit",
            ));
        }
        let mut seen = BTreeSet::new();
        let mut previous: Option<(u64, &str)> = None;
        for thread in &self.threads {
            thread.validate()?;
            if !seen.insert(thread.thread_id.as_str()) {
                return Err(ContractValidationError::new(
                    "threads",
                    "must contain unique threads",
                ));
            }
            let current = (
                thread.latest_workspace_event_sequence,
                thread.thread_id.as_str(),
            );
            if current.0 > self.snapshot_workspace_event_sequence {
                return Err(ContractValidationError::new(
                    "threads",
                    "cannot exceed the page snapshot event sequence",
                ));
            }
            if previous.is_some_and(|value| {
                value.0 < current.0 || (value.0 == current.0 && value.1 >= current.1)
            }) {
                return Err(ContractValidationError::new(
                    "threads",
                    "must use descending event order and ascending id ties",
                ));
            }
            previous = Some(current);
        }
        if self.next_before_workspace_event_sequence.is_some()
            != self.next_before_thread_id.is_some()
        {
            return Err(ContractValidationError::new(
                "next_before_thread_id",
                "must be paired with the event cursor",
            ));
        }
        if self
            .next_before_workspace_event_sequence
            .is_some_and(|cursor| cursor > self.snapshot_workspace_event_sequence)
        {
            return Err(ContractValidationError::new(
                "next_before_workspace_event_sequence",
                "cannot exceed the page snapshot event sequence",
            ));
        }
        validate_optional_lower_hex(
            "next_before_thread_id",
            self.next_before_thread_id.as_deref(),
            32,
        )?;
        if self.next_before_thread_id.is_some() && self.threads.is_empty() {
            return Err(ContractValidationError::new(
                "next_before_thread_id",
                "requires a non-empty page",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessage {
    pub message_id: String,
    pub thread_id: String,
    pub author_member_id: String,
    pub author_display_name: String,
    pub author_role_id: String,
    pub author_role_label: String,
    pub author_role_kind: crate::ServerRoleKind,
    pub reply_to_message_id: Option<String>,
    pub body_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub thread_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub workspace_event_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerConversationMessage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("message_id", &self.message_id, 32)?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_lower_hex("author_member_id", &self.author_member_id, 32)?;
        validate_visible("author_display_name", &self.author_display_name, 128)?;
        validate_role_id("author_role_id", &self.author_role_id)?;
        validate_visible("author_role_label", &self.author_role_label, 128)?;
        validate_optional_lower_hex(
            "reply_to_message_id",
            self.reply_to_message_id.as_deref(),
            32,
        )?;
        if self.author_role_id == "framework" {
            if self.body_text.is_empty()
                || self.body_text.len() > SERVER_CONVERSATION_MAX_BODY_BYTES
                || self.body_text.chars().count() > SERVER_CONVERSATION_MAX_BODY_CHARS
            {
                return Err(ContractValidationError::new(
                    "body_text",
                    "must fit the framework output segment bounds",
                ));
            }
        } else {
            validate_body(&self.body_text)?;
        }
        if self.thread_sequence == 0
            || self.workspace_event_sequence == 0
            || self.created_at_unix_ms == 0
        {
            return Err(ContractValidationError::new(
                "thread_sequence",
                "message sequences and creation time must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessagesRequest {
    pub session: ServerConversationSessionRequest,
    pub thread_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub before_thread_sequence: Option<u64>,
    pub limit: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

impl ServerConversationMessagesRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        if self.before_thread_sequence == Some(0) {
            return Err(ContractValidationError::new(
                "before_thread_sequence",
                "must be non-zero when present",
            ));
        }
        validate_page_limit(
            "limit",
            self.limit,
            SERVER_CONVERSATION_MAX_MESSAGE_PAGE_SIZE,
        )?;
        validate_now(self.now_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessagePage {
    pub thread_id: String,
    pub messages: Vec<ServerConversationMessage>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_before_thread_sequence: Option<u64>,
}

impl ServerConversationMessagePage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        if self.messages.len() > SERVER_CONVERSATION_MAX_MESSAGE_PAGE_SIZE as usize {
            return Err(ContractValidationError::new(
                "messages",
                "must fit the message page limit",
            ));
        }
        let mut previous = 0;
        for message in &self.messages {
            message.validate()?;
            if message.thread_id != self.thread_id || message.thread_sequence <= previous {
                return Err(ContractValidationError::new(
                    "messages",
                    "must be bound to the thread in ascending sequence order",
                ));
            }
            previous = message.thread_sequence;
        }
        if self.next_before_thread_sequence == Some(0) {
            return Err(ContractValidationError::new(
                "next_before_thread_sequence",
                "must be non-zero when present",
            ));
        }
        if self.next_before_thread_sequence.is_some() && self.messages.is_empty() {
            return Err(ContractValidationError::new(
                "next_before_thread_sequence",
                "requires a non-empty page",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerConversationMessageTarget {
    PublicRoom,
    DirectMember { member_id: String },
    DirectThread { thread_id: String },
    Group { thread_id: String },
}

impl ServerConversationMessageTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::PublicRoom => Ok(()),
            Self::DirectMember { member_id } => validate_lower_hex("member_id", member_id, 32),
            Self::Group { thread_id } | Self::DirectThread { thread_id } => {
                validate_lower_hex("thread_id", thread_id, 32)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessageSendRequest {
    pub session: ServerConversationSessionRequest,
    pub mutation_id: String,
    pub target: ServerConversationMessageTarget,
    pub reply_to_message_id: Option<String>,
    pub body_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerConversationMessageSendRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        self.target.validate()?;
        validate_optional_lower_hex(
            "reply_to_message_id",
            self.reply_to_message_id.as_deref(),
            32,
        )?;
        validate_body(&self.body_text)?;
        validate_now(self.created_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationMessageSendResult {
    pub thread: ServerConversationThreadSummary,
    pub message: ServerConversationMessage,
}

impl ServerConversationMessageSendResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.thread.validate()?;
        self.message.validate()?;
        if self.thread.thread_id != self.message.thread_id
            || self.thread.latest_thread_sequence != self.message.thread_sequence
            || self.thread.latest_workspace_event_sequence != self.message.workspace_event_sequence
        {
            return Err(ContractValidationError::new(
                "message",
                "must be the latest message in the returned thread",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationReadRequest {
    pub session: ServerConversationSessionRequest,
    pub mutation_id: String,
    pub thread_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub last_read_thread_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerConversationReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_now(self.updated_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationReadResult {
    pub thread_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub last_read_thread_sequence: u64,
}

impl ServerConversationReadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationPresenceDraft {
    pub state: ServerConversationPresenceState,
    pub status_text: String,
    #[serde(default)]
    pub pixel_room: Option<ServerConversationPixelRoomProjection>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ttl_ms: u64,
}

impl ServerConversationPresenceDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible_or_empty(
            "status_text",
            &self.status_text,
            SERVER_CONVERSATION_MAX_PRESENCE_CHARS,
        )?;
        if let Some(pixel_room) = &self.pixel_room {
            pixel_room.validate()?;
        }
        if !(SERVER_CONVERSATION_MIN_PRESENCE_TTL_MS..=SERVER_CONVERSATION_MAX_PRESENCE_TTL_MS)
            .contains(&self.ttl_ms)
        {
            return Err(ContractValidationError::new(
                "ttl_ms",
                "must fit the bounded presence lifetime",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationPresenceUpdateRequest {
    pub session: ServerConversationSessionRequest,
    pub mutation_id: String,
    pub presence: Option<ServerConversationPresenceDraft>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerConversationPresenceUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        if let Some(presence) = &self.presence {
            presence.validate()?;
        }
        validate_now(self.updated_at_unix_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerConversationPresenceUpdateResult {
    pub member_id: String,
    pub presence: Option<ServerConversationPresence>,
}

impl ServerConversationPresenceUpdateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("member_id", &self.member_id, 32)?;
        if let Some(presence) = &self.presence {
            presence.validate()?;
        }
        Ok(())
    }
}

fn validate_page_limit(
    field: &'static str,
    value: u32,
    maximum: u32,
) -> Result<(), ContractValidationError> {
    if value == 0 || value > maximum {
        Err(ContractValidationError::new(
            field,
            "must fit the bounded page size",
        ))
    } else {
        Ok(())
    }
}

fn validate_roster_revision(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 256 || value.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(ContractValidationError::new("profile_revision","requires an original bounded revision"));
    }
    Ok(())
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

fn validate_optional_lower_hex(
    field: &'static str,
    value: Option<&str>,
    length: usize,
) -> Result<(), ContractValidationError> {
    value.map_or(Ok(()), |value| validate_lower_hex(field, value, length))
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != length
        || value.bytes().all(|byte| byte == b'0')
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            field,
            "must be a non-zero lower hexadecimal identifier",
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
            "must be a bounded role identifier",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty()
        || value.chars().count() > maximum_chars
        || value.chars().any(char::is_control)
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
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.chars().count() > maximum_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must be bounded visible text",
        ));
    }
    Ok(())
}

fn validate_body(value: &str) -> Result<(), ContractValidationError> {
    if value.trim().is_empty()
        || value.chars().count() > SERVER_CONVERSATION_MAX_BODY_CHARS
        || value.len() > SERVER_CONVERSATION_MAX_BODY_BYTES
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ContractValidationError::new(
            "body_text",
            "must be bounded message text",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> ServerConversationSessionRequest {
        ServerConversationSessionRequest {
            workspace_id: "1".repeat(32),
            session_id: "2".repeat(32),
            member_id: "3".repeat(32),
            session_policy_generation: 1,
        }
    }

    #[test]
    fn server_conversation_roster_tags_preserve_original_members_and_keep_history_local() {
        let mut page=ServerConversationRosterPage {version:1,server_id:"1".repeat(32),workspace_id:"2".repeat(32),
            audience:ServerConversationRosterAudience::OwnerHistory,source_now_unix_ms:1_000,next_after_actor_id:None,
            entries:vec![ServerConversationRosterEntry {actor_id:"3".repeat(32),display_name:"Member".into(),is_self:true,
                connection:None,source:ServerConversationRosterSource::Member {member_id:"3".repeat(32),status:crate::ServerMemberStatus::Removed}},
                ServerConversationRosterEntry {actor_id:"4".repeat(32),display_name:"Guest Beichen".into(),is_self:false,
                    connection:None,source:ServerConversationRosterSource::GuestAi {owner_member_id:"3".repeat(32),
                        source_workspace_id:"5".repeat(32),enabled:false}},
                ServerConversationRosterEntry {actor_id:"6".repeat(32),display_name:"Native source Beichen".into(),is_self:false,
                    connection:None,source:ServerConversationRosterSource::NativeSoftware {source_ref:crate::PdiSoftwareSourceRefV1 {
                        person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"native-source".into(),software_id:"beichen".into()},
                        accepting:false,profile_revision:"profile-1".into()}},
                ServerConversationRosterEntry {actor_id:"7".repeat(32),display_name:"Host Beichen".into(),is_self:false,
                    connection:None,source:ServerConversationRosterSource::HostFramework {enabled:false,profile_revision:"1".into()}},
            ]};
        page.validate().unwrap();
        let mut current=page.clone();current.audience=ServerConversationRosterAudience::CurrentProjection;
        assert!(current.validate().is_err());
        let value=serde_json::to_value(&page).unwrap();
        assert!(value["entries"][3]["source"].get("source_ref").is_none(),"old framework has no manufactured native source");
        for field in ["admin_note","profile_answers","device_public_key","credential"] {
            assert!(value["entries"][0].get(field).is_none());
            let mut changed=value.clone();changed["entries"][0][field]=serde_json::json!("not public");
            assert!(serde_json::from_value::<ServerConversationRosterPage>(changed).is_err());
        }
        page.entries[1].is_self=true;
        assert!(page.validate().is_err());
    }

    #[test]
    fn server_conversation_roster_request_is_bounded_and_not_an_audience_selector() {
        let request=ServerConversationRosterRequest {session:session(),after_actor_id:None,limit:100,now_unix_ms:1};
        request.validate().unwrap();
        let mut changed=request.clone();changed.limit=101;assert!(changed.validate().is_err());
        let mut value=serde_json::to_value(request).unwrap();
        value["audience"]=serde_json::json!("owner_history");
        assert!(serde_json::from_value::<ServerConversationRosterRequest>(value).is_err());
    }

    #[test]
    fn direct_send_is_bounded_and_carries_no_sender_claims() {
        let request = ServerConversationMessageSendRequest {
            session: session(),
            mutation_id: "4".repeat(32),
            target: ServerConversationMessageTarget::DirectMember {
                member_id: "5".repeat(32),
            },
            reply_to_message_id: None,
            body_text: "hello".to_owned(),
            created_at_unix_ms: 1,
        };
        request.validate().expect("valid send");
        let json = serde_json::to_value(request).expect("serialize");
        assert!(json.get("author_member_id").is_none());
        assert!(json.get("author_role_id").is_none());
    }

    #[test]
    fn thread_cursor_requires_a_paired_stable_tie_breaker() {
        let mut request = ServerConversationThreadListRequest {
            session: session(),
            snapshot_workspace_event_sequence: None,
            before_workspace_event_sequence: Some(2),
            before_thread_id: None,
            limit: 20,
            now_unix_ms: 1,
        };
        assert!(request.validate().is_err());
        request.before_thread_id = Some("5".repeat(32));
        assert!(request.validate().is_err());
        request.snapshot_workspace_event_sequence = Some(3);
        request.validate().expect("stable snapshot cursor");
    }

    #[test]
    fn presence_ttl_and_message_body_fail_closed() {
        let presence = ServerConversationPresenceDraft {
            state: ServerConversationPresenceState::Focusing,
            status_text: "working".to_owned(),
            pixel_room: None,
            ttl_ms: SERVER_CONVERSATION_MAX_PRESENCE_TTL_MS + 1,
        };
        assert!(presence.validate().is_err());

        let mut room_presence = ServerConversationPresenceDraft {
            state: ServerConversationPresenceState::Available,
            status_text: "at the desk".to_owned(),
            pixel_room: Some(ServerConversationPixelRoomProjection {
                x_per_mille: 450,
                y_per_mille: 680,
                activity: ServerConversationPixelRoomActivity::Furniture,
                furniture_id: Some(ServerConversationPixelRoomFurnitureId::Desk),
            }),
            ttl_ms: 60_000,
        };
        room_presence.validate().expect("bounded room projection");
        room_presence.pixel_room.as_mut().expect("room").x_per_mille = 69;
        assert!(room_presence.validate().is_err());
        room_presence.pixel_room.as_mut().expect("room").x_per_mille = 450;
        room_presence
            .pixel_room
            .as_mut()
            .expect("room")
            .furniture_id = None;
        assert!(room_presence.validate().is_err());

        let mut send = ServerConversationMessageSendRequest {
            session: session(),
            mutation_id: "4".repeat(32),
            target: ServerConversationMessageTarget::PublicRoom,
            reply_to_message_id: None,
            body_text: "x".repeat(SERVER_CONVERSATION_MAX_BODY_CHARS + 1),
            created_at_unix_ms: 1,
        };
        assert!(send.validate().is_err());
        send.body_text = " ".repeat(SERVER_CONVERSATION_MAX_BODY_CHARS);
        assert!(send.validate().is_err());
        send.body_text = "line one\nline two".to_owned();
        send.validate().expect("newlines are valid message text");
    }

    #[test]
    fn framework_output_segments_preserve_whitespace_without_relaxing_user_input() {
        let mut message = ServerConversationMessage {
            message_id: "1".repeat(32),
            thread_id: "2".repeat(32),
            author_member_id: "3".repeat(32),
            author_display_name: "Beichen".to_owned(),
            author_role_id: "framework".to_owned(),
            author_role_label: "Beichen".to_owned(),
            author_role_kind: crate::ServerRoleKind::Custom,
            reply_to_message_id: None,
            body_text: " ".repeat(SERVER_CONVERSATION_MAX_BODY_CHARS),
            thread_sequence: 1,
            workspace_event_sequence: 1,
            created_at_unix_ms: 1,
        };
        message
            .validate()
            .expect("trusted whitespace output segment");
        message.body_text.push(' ');
        assert!(message.validate().is_err());
        message.body_text = " ".to_owned();
        message.author_role_id = "member".to_owned();
        assert!(message.validate().is_err());
        message.author_role_id = "framework".to_owned();
        message.body_text.clear();
        assert!(message.validate().is_err());
    }

    #[test]
    fn public_history_visibility_is_explicit_and_unknown_values_fail_closed() {
        let policy = ServerConversationPublicHistoryVisibility::AllActiveMembers;
        assert_eq!(
            serde_json::to_value(policy).expect("serialize public history policy"),
            serde_json::json!("all_active_members")
        );
        assert!(
            serde_json::from_value::<ServerConversationPublicHistoryVisibility>(serde_json::json!(
                "members_since_join"
            ))
            .is_err()
        );

        let missing_policy = serde_json::json!({
            "members": [],
            "next_after_member_id": null
        });
        assert!(serde_json::from_value::<ServerConversationDirectoryPage>(missing_policy).is_err());
    }
}
