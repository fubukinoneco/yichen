use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::server_policy::validate_roles;
use crate::{ContractValidationError, SERVER_POLICY_MAX_RULE_ROLES, ServerRoleDefinition};

pub const SERVER_FORUM_SCHEMA_VERSION: u16 = 1;
pub const SERVER_FORUM_MAX_TITLE_CHARS: usize = 120;
pub const SERVER_FORUM_MAX_BODY_CHARS: usize = 20_000;
pub const SERVER_FORUM_MAX_TAGS_PER_THREAD: usize = 12;
pub const SERVER_FORUM_MAX_RESOURCE_QUOTES: usize = 16;
pub const SERVER_FORUM_MAX_BOARDS: usize = 128;
pub const SERVER_FORUM_MAX_TAGS: usize = 256;
pub const SERVER_FORUM_MAX_LATEST_POSTS: u32 = 20;
pub const SERVER_FORUM_MAX_EXCERPT_CHARS: usize = 280;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerForumContentState {
    Visible,
    DeletedPendingReview,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerForumResourceScope {
    PersonalWorkspace,
    ServerWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumResourceQuote {
    pub scope: ServerForumResourceScope,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub title: String,
    pub summary: String,
    pub cited_location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_ref: Option<String>,
}

impl ServerForumResourceQuote {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 {
            return Err(ContractValidationError::new(
                "resource_id",
                "must be non-zero",
            ));
        }
        validate_visible("title", &self.title, 160)?;
        validate_visible("summary", &self.summary, 512)?;
        validate_visible("cited_location", &self.cited_location, 256)?;
        if let Some(thumbnail_ref) = &self.thumbnail_ref {
            validate_identifier("thumbnail_ref", thumbnail_ref, 128)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumBoard {
    pub board_id: String,
    pub display_name: String,
    pub description: String,
    pub state: ServerForumContentState,
    pub sort_order: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlBoard {
    pub board_id: String,
    pub display_name: String,
    pub description: String,
    pub state: ServerForumContentState,
    pub sort_order: i32,
    pub allowed_role_ids: Vec<String>,
}

impl ServerForumControlBoard {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        ServerForumBoard {
            board_id: self.board_id.clone(),
            display_name: self.display_name.clone(),
            description: self.description.clone(),
            state: self.state,
            sort_order: self.sort_order,
        }
        .validate()?;
        validate_forum_role_ids(&self.allowed_role_ids, false)
    }
}

impl ServerForumBoard {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("board_id", &self.board_id, 32)?;
        validate_visible("display_name", &self.display_name, 80)?;
        validate_visible("description", &self.description, 512)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumTag {
    pub tag_id: String,
    pub label: String,
}

impl ServerForumTag {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("tag_id", &self.tag_id, 32)?;
        validate_visible("label", &self.label, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumThreadSummary {
    pub thread_id: String,
    pub board_id: String,
    pub title: String,
    pub author_member_id: String,
    pub author_display_name: String,
    pub author_role_id: String,
    pub author_role_label: String,
    pub state: ServerForumContentState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reply_count: u64,
    pub tag_ids: Vec<String>,
    pub tag_labels: Vec<String>,
}

impl ServerForumThreadSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_lower_hex("board_id", &self.board_id, 32)?;
        validate_lower_hex("author_member_id", &self.author_member_id, 32)?;
        validate_visible("author_display_name", &self.author_display_name, 128)?;
        validate_identifier("author_role_id", &self.author_role_id, 64)?;
        validate_visible("author_role_label", &self.author_role_label, 128)?;
        validate_visible("title", &self.title, SERVER_FORUM_MAX_TITLE_CHARS)?;
        validate_tag_ids(&self.tag_ids)?;
        if self.tag_labels.len() != self.tag_ids.len() {
            return Err(ContractValidationError::new(
                "tag_labels",
                "must align exactly with tag_ids",
            ));
        }
        for label in &self.tag_labels {
            validate_visible("tag_labels", label, 32)?;
        }
        if self.created_at_unix_ms == 0 || self.updated_at_unix_ms < self.created_at_unix_ms {
            return Err(ContractValidationError::new(
                "updated_at_unix_ms",
                "must follow creation time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumPost {
    pub post_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_post_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_post_id: Option<String>,
    pub author_member_id: String,
    pub author_display_name: String,
    pub author_role_id: String,
    pub author_role_label: String,
    pub body_text: String,
    pub resource_quotes: Vec<ServerForumResourceQuote>,
    pub state: ServerForumContentState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub edited_at_unix_ms: Option<u64>,
}

impl ServerForumPost {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("post_id", &self.post_id, 32)?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        if let Some(parent_post_id) = &self.parent_post_id {
            validate_lower_hex("parent_post_id", parent_post_id, 32)?;
        }
        if let Some(quote_post_id) = &self.quote_post_id {
            validate_lower_hex("quote_post_id", quote_post_id, 32)?;
        }
        validate_lower_hex("author_member_id", &self.author_member_id, 32)?;
        validate_visible("author_display_name", &self.author_display_name, 128)?;
        validate_identifier("author_role_id", &self.author_role_id, 64)?;
        validate_visible("author_role_label", &self.author_role_label, 128)?;
        validate_body(&self.body_text)?;
        validate_resource_quotes(&self.resource_quotes)?;
        if self.revision == 0 || self.created_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "revision",
                "and created_at_unix_ms must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumLatestPost {
    pub post_id: String,
    pub thread_id: String,
    pub board_id: String,
    pub thread_title: String,
    pub author_member_id: String,
    pub author_display_name: String,
    pub author_role_id: String,
    pub author_role_label: String,
    pub body_excerpt: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerForumLatestPost {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("post_id", &self.post_id, 32)?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        validate_lower_hex("board_id", &self.board_id, 32)?;
        validate_visible(
            "thread_title",
            &self.thread_title,
            SERVER_FORUM_MAX_TITLE_CHARS,
        )?;
        validate_lower_hex("author_member_id", &self.author_member_id, 32)?;
        validate_visible("author_display_name", &self.author_display_name, 128)?;
        validate_identifier("author_role_id", &self.author_role_id, 64)?;
        validate_visible("author_role_label", &self.author_role_label, 128)?;
        validate_excerpt(&self.body_excerpt)?;
        if self.created_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "created_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumSessionRequest {
    pub workspace_id: String,
    pub session_id: String,
    pub member_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_policy_generation: u64,
}

impl ServerForumSessionRequest {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumThreadCreateRequest {
    pub session: ServerForumSessionRequest,
    pub board_id: String,
    pub title: String,
    pub body_text: String,
    pub tag_ids: Vec<String>,
    pub resource_quotes: Vec<ServerForumResourceQuote>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerForumThreadCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("board_id", &self.board_id, 32)?;
        validate_visible("title", &self.title, SERVER_FORUM_MAX_TITLE_CHARS)?;
        validate_body(&self.body_text)?;
        validate_tag_ids(&self.tag_ids)?;
        validate_resource_quotes(&self.resource_quotes)?;
        if self.created_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "created_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumReplyCreateRequest {
    pub session: ServerForumSessionRequest,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_post_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_post_id: Option<String>,
    pub body_text: String,
    pub resource_quotes: Vec<ServerForumResourceQuote>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ServerForumReplyCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        validate_lower_hex("thread_id", &self.thread_id, 32)?;
        if let Some(parent_post_id) = &self.parent_post_id {
            validate_lower_hex("parent_post_id", parent_post_id, 32)?;
        }
        if let Some(quote_post_id) = &self.quote_post_id {
            validate_lower_hex("quote_post_id", quote_post_id, 32)?;
        }
        validate_body(&self.body_text)?;
        validate_resource_quotes(&self.resource_quotes)?;
        if self.created_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "created_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumAdminActor {
    pub workspace_id: String,
    pub actor_person_id: String,
    pub actor_device_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ServerForumAdminActor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        validate_lower_hex("actor_person_id", &self.actor_person_id, 64)?;
        validate_lower_hex("actor_device_id", &self.actor_device_id, 32)?;
        if self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "updated_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumSettingsChangeRequest {
    pub actor: ServerForumAdminActor,
    pub enabled: bool,
}

impl ServerForumSettingsChangeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumBoardCreateRequest {
    pub actor: ServerForumAdminActor,
    pub display_name: String,
    pub description: String,
    pub sort_order: i32,
}

impl ServerForumBoardCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()?;
        validate_visible("display_name", &self.display_name, 80)?;
        validate_visible("description", &self.description, 512)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumBoardMergeRequest {
    pub actor: ServerForumAdminActor,
    pub source_board_id: String,
    pub target_board_id: String,
}

impl ServerForumBoardMergeRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()?;
        validate_lower_hex("source_board_id", &self.source_board_id, 32)?;
        validate_lower_hex("target_board_id", &self.target_board_id, 32)?;
        if self.source_board_id == self.target_board_id {
            return Err(ContractValidationError::new(
                "target_board_id",
                "must differ from source",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumTagCreateRequest {
    pub actor: ServerForumAdminActor,
    pub label: String,
}

impl ServerForumTagCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()?;
        validate_visible("label", &self.label, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumTrashReviewRequest {
    pub actor: ServerForumAdminActor,
    pub trash_id: String,
    pub confirm_remove: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlSnapshotRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlSnapshot {
    pub schema_version: u16,
    pub workspace_id: String,
    /// Effective availability. True only when both the service and content export are enabled.
    pub enabled: bool,
    pub service_enabled: bool,
    pub content_enabled: bool,
    pub roles: Vec<ServerRoleDefinition>,
    pub boards: Vec<ServerForumControlBoard>,
    pub tags: Vec<ServerForumTag>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub refreshed_at_unix_ms: u64,
}

impl ServerForumControlSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_FORUM_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "must match the server forum schema",
            ));
        }
        validate_lower_hex("workspace_id", &self.workspace_id, 32)?;
        if self.enabled != (self.service_enabled && self.content_enabled) {
            return Err(ContractValidationError::new(
                "enabled",
                "must reflect both forum availability switches",
            ));
        }
        validate_roles(&self.roles)?;
        let role_ids = self
            .roles
            .iter()
            .map(|role| role.role_id.as_str())
            .collect::<BTreeSet<_>>();
        if self.boards.len() > SERVER_FORUM_MAX_BOARDS {
            return Err(ContractValidationError::new(
                "boards",
                "must contain a bounded board list",
            ));
        }
        let mut previous: Option<(i32, &str)> = None;
        for board in &self.boards {
            board.validate()?;
            if board
                .allowed_role_ids
                .iter()
                .any(|role_id| !role_ids.contains(role_id.as_str()))
            {
                return Err(ContractValidationError::new(
                    "boards.allowed_role_ids",
                    "must reference roles from the same control snapshot",
                ));
            }
            let current = (board.sort_order, board.board_id.as_str());
            if previous.is_some_and(|value| value >= current) {
                return Err(ContractValidationError::new(
                    "boards",
                    "must be sorted and unique",
                ));
            }
            previous = Some(current);
        }
        if self.tags.len() > SERVER_FORUM_MAX_TAGS {
            return Err(ContractValidationError::new(
                "tags",
                "must contain a bounded tag list",
            ));
        }
        let mut previous_tag_id: Option<&str> = None;
        for tag in &self.tags {
            tag.validate()?;
            if previous_tag_id.is_some_and(|value| value >= tag.tag_id.as_str()) {
                return Err(ContractValidationError::new(
                    "tags",
                    "must be sorted by tag_id and unique",
                ));
            }
            previous_tag_id = Some(&tag.tag_id);
        }
        if self.refreshed_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "refreshed_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlCreateBoardRequest {
    pub display_name: String,
    pub description: String,
    pub sort_order: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlCreateTagRequest {
    pub label: String,
}

impl ServerForumControlCreateTagRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("label", &self.label, 32)
    }
}

impl ServerForumControlCreateBoardRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("display_name", &self.display_name, 80)?;
        validate_visible("description", &self.description, 512)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlMergeBoardRequest {
    pub source_board_id: String,
    pub target_board_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumControlSetBoardRolesRequest {
    pub board_id: String,
    pub allowed_role_ids: Vec<String>,
}

impl ServerForumControlSetBoardRolesRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("board_id", &self.board_id, 32)?;
        validate_forum_role_ids(&self.allowed_role_ids, true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerForumBoardRolesSetRequest {
    pub actor: ServerForumAdminActor,
    pub board_id: String,
    pub allowed_role_ids: Vec<String>,
}

impl ServerForumBoardRolesSetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()?;
        validate_lower_hex("board_id", &self.board_id, 32)?;
        validate_forum_role_ids(&self.allowed_role_ids, true)
    }
}

impl ServerForumControlMergeBoardRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("source_board_id", &self.source_board_id, 32)?;
        validate_lower_hex("target_board_id", &self.target_board_id, 32)?;
        if self.source_board_id == self.target_board_id {
            return Err(ContractValidationError::new(
                "target_board_id",
                "must differ from source",
            ));
        }
        Ok(())
    }
}

impl ServerForumTrashReviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()?;
        validate_lower_hex("trash_id", &self.trash_id, 32)
    }
}

fn validate_tag_ids(tag_ids: &[String]) -> Result<(), ContractValidationError> {
    if tag_ids.len() > SERVER_FORUM_MAX_TAGS_PER_THREAD {
        return Err(ContractValidationError::new(
            "tag_ids",
            "must contain a bounded tag list",
        ));
    }
    let mut previous = None;
    for tag_id in tag_ids {
        validate_lower_hex("tag_id", tag_id, 32)?;
        if previous.is_some_and(|value: &String| value >= tag_id) {
            return Err(ContractValidationError::new(
                "tag_ids",
                "must be sorted and unique",
            ));
        }
        previous = Some(tag_id);
    }
    Ok(())
}

fn validate_forum_role_ids(
    role_ids: &[String],
    require_non_empty: bool,
) -> Result<(), ContractValidationError> {
    if (require_non_empty && role_ids.is_empty()) || role_ids.len() > SERVER_POLICY_MAX_RULE_ROLES {
        return Err(ContractValidationError::new(
            "allowed_role_ids",
            "must contain a bounded non-empty role list",
        ));
    }
    let mut previous = None;
    for role_id in role_ids {
        if role_id.is_empty()
            || role_id.len() > 64
            || !role_id.is_ascii()
            || !role_id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(ContractValidationError::new(
                "allowed_role_id",
                "must contain a stable lowercase role identifier",
            ));
        }
        if previous.is_some_and(|value: &String| value >= role_id) {
            return Err(ContractValidationError::new(
                "allowed_role_ids",
                "must be sorted and unique",
            ));
        }
        previous = Some(role_id);
    }
    Ok(())
}

fn validate_resource_quotes(
    quotes: &[ServerForumResourceQuote],
) -> Result<(), ContractValidationError> {
    if quotes.len() > SERVER_FORUM_MAX_RESOURCE_QUOTES {
        return Err(ContractValidationError::new(
            "resource_quotes",
            "must contain a bounded quote list",
        ));
    }
    for quote in quotes {
        quote.validate()?;
    }
    Ok(())
}

fn validate_body(value: &str) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0
        || chars > SERVER_FORUM_MAX_BODY_CHARS
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\t' | '\n' | '\r'))
    {
        return Err(ContractValidationError::new(
            "body_text",
            "must contain bounded text",
        ));
    }
    Ok(())
}

fn validate_excerpt(value: &str) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0
        || chars > SERVER_FORUM_MAX_EXCERPT_CHARS
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\t' | '\n' | '\r'))
    {
        return Err(ContractValidationError::new(
            "body_excerpt",
            "must contain bounded text",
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
        || value.bytes().any(|byte| {
            !(byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'
                || byte == b'.'
                || byte == b'/')
        })
    {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded ASCII identifier",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain non-zero lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_quote_is_description_not_file_upload() {
        let quote = ServerForumResourceQuote {
            scope: ServerForumResourceScope::ServerWorkspace,
            resource_id: 7,
            title: "资源说明".to_owned(),
            summary: "这里只记录引用说明，不上传文件本体。".to_owned(),
            cited_location: "第 3 章".to_owned(),
            thumbnail_ref: Some("thumb/default".to_owned()),
        };
        quote.validate().expect("valid quote");
        let json = serde_json::to_string(&quote).expect("json");
        for forbidden in ["upload", "download", "absolute_path", "file_bytes"] {
            assert!(!json.contains(forbidden));
        }
    }

    #[test]
    fn reply_supports_nested_and_quoted_posts() {
        let post = ServerForumPost {
            post_id: "1".repeat(32),
            thread_id: "2".repeat(32),
            parent_post_id: Some("3".repeat(32)),
            quote_post_id: Some("4".repeat(32)),
            author_member_id: "5".repeat(32),
            author_display_name: "小满".to_owned(),
            author_role_id: "member".to_owned(),
            author_role_label: "成员".to_owned(),
            body_text: "楼中楼回复".to_owned(),
            resource_quotes: Vec::new(),
            state: ServerForumContentState::Visible,
            revision: 1,
            created_at_unix_ms: 100,
            edited_at_unix_ms: None,
        };
        post.validate().expect("valid nested reply");
    }

    #[test]
    fn forum_body_allows_line_breaks_but_rejects_unsafe_controls() {
        validate_body("first line\n\tsecond line\r\n").expect("formatted body");
        assert!(validate_body("unsafe\0body").is_err());
        assert!(validate_body("unsafe\u{001f}body").is_err());
    }

    #[test]
    fn latest_post_excerpt_is_bounded_but_keeps_readable_line_breaks() {
        let post = ServerForumLatestPost {
            post_id: "1".repeat(32),
            thread_id: "2".repeat(32),
            board_id: "3".repeat(32),
            thread_title: "topic".to_owned(),
            author_member_id: "4".repeat(32),
            author_display_name: "小满".to_owned(),
            author_role_id: "member".to_owned(),
            author_role_label: "成员".to_owned(),
            body_excerpt: "first line\nsecond line".to_owned(),
            created_at_unix_ms: 1,
        };
        post.validate().expect("valid latest post");
        let mut invalid = post;
        invalid.body_excerpt = "x".repeat(SERVER_FORUM_MAX_EXCERPT_CHARS + 1);
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn forum_control_snapshot_exposes_both_switches() {
        let snapshot = ServerForumControlSnapshot {
            schema_version: SERVER_FORUM_SCHEMA_VERSION,
            workspace_id: "1".repeat(32),
            enabled: false,
            service_enabled: true,
            content_enabled: false,
            roles: crate::default_server_roles(),
            boards: vec![ServerForumControlBoard {
                board_id: "2".repeat(32),
                display_name: "General".to_owned(),
                description: "General discussion".to_owned(),
                state: ServerForumContentState::Visible,
                sort_order: 10,
                allowed_role_ids: vec!["member".to_owned()],
            }],
            tags: vec![ServerForumTag {
                tag_id: "3".repeat(32),
                label: "Planning".to_owned(),
            }],
            refreshed_at_unix_ms: 1,
        };
        snapshot.validate().expect("valid split-switch snapshot");
        let mut invalid = snapshot;
        invalid.boards[0].allowed_role_ids = vec!["missing_role".to_owned()];
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn forum_board_role_control_requires_a_sorted_non_empty_role_list() {
        let request = ServerForumControlSetBoardRolesRequest {
            board_id: "2".repeat(32),
            allowed_role_ids: vec!["administrator".to_owned(), "member".to_owned()],
        };
        request.validate().expect("valid board roles");

        let mut empty = request.clone();
        empty.allowed_role_ids.clear();
        assert!(empty.validate().is_err());

        let mut unsorted = request;
        unsorted.allowed_role_ids.reverse();
        assert!(unsorted.validate().is_err());

        let unassigned_board = ServerForumControlBoard {
            board_id: "3".repeat(32),
            display_name: "Unassigned".to_owned(),
            description: "Owner can restore access after a role is deleted".to_owned(),
            state: ServerForumContentState::Visible,
            sort_order: 20,
            allowed_role_ids: Vec::new(),
        };
        unassigned_board
            .validate()
            .expect("control snapshot may expose an owner-only board");
    }
}
