use super::*;
use base64ct::{Base64, Encoding};

pub const SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT: u32 = 32;
pub const SERVER_CONVERSATION_GUEST_AI_MAX_AVATAR_BYTES: usize = 32_768;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationIngressAuthorKind {
    User,
    Bot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerConversationGuestAiStatusPhase {
    Idle,
    Queued,
    Thinking,
    Tool,
    Responding,
    Waiting,
    Qq,
}

impl ServerConversationGuestAiStatusPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Queued => "queued",
            Self::Thinking => "thinking",
            Self::Tool => "tool",
            Self::Responding => "responding",
            Self::Waiting => "waiting",
            Self::Qq => "qq",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiStatusRequest {
    pub mutation_id: String,
    pub source_workspace_id: String,
    pub actor_id: String,
    pub phase: ServerConversationGuestAiStatusPhase,
}

impl ServerConversationGuestAiStatusRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_guest_mutation(&self.mutation_id, &self.source_workspace_id, &self.actor_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiStatusResult {
    pub actor_id: String,
    pub phase: ServerConversationGuestAiStatusPhase,
}

impl ServerConversationGuestAiStatusResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("actor_id", &self.actor_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiActor {
    pub actor_id: String,
    pub owner_member_id: String,
    pub source_workspace_id: String,
    pub display_name: String,
    pub avatar_data_url: Option<String>,
    pub enabled: bool,
}

impl ServerConversationGuestAiActor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("actor_id", &self.actor_id, 32)?;
        validate_lower_hex("owner_member_id", &self.owner_member_id, 32)?;
        validate_lower_hex("source_workspace_id", &self.source_workspace_id, 32)?;
        validate_guest_profile(&self.display_name, self.avatar_data_url.as_deref())
    }
}

/// Capability arguments contain no caller identity; the server supplies the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiRegisterRequest {
    pub mutation_id: String,
    pub source_workspace_id: String,
    pub display_name: String,
    pub avatar_data_url: Option<String>,
    pub enabled: bool,
}

impl ServerConversationGuestAiRegisterRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("mutation_id", &self.mutation_id, 32)?;
        validate_lower_hex("source_workspace_id", &self.source_workspace_id, 32)?;
        validate_guest_profile(&self.display_name, self.avatar_data_url.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiRegisterResult {
    pub actor: ServerConversationGuestAiActor,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub watermark: u64,
}

impl ServerConversationGuestAiRegisterResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.actor.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiDirectoryRequest {
    #[serde(default)]
    pub after_actor_id: Option<String>,
    #[serde(default = "default_guest_ai_limit")]
    pub limit: u32,
}

impl ServerConversationGuestAiDirectoryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_lower_hex("after_actor_id", self.after_actor_id.as_deref(), 32)?;
        validate_page_limit(
            "limit",
            self.limit,
            SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiDirectoryPage {
    pub actors: Vec<ServerConversationGuestAiActor>,
    pub next_after_actor_id: Option<String>,
}

impl ServerConversationGuestAiDirectoryPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.actors.len() > SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT as usize {
            return Err(ContractValidationError::new(
                "actors",
                "must fit the relay directory limit",
            ));
        }
        let mut previous = None;
        for actor in &self.actors {
            actor.validate()?;
            if previous.is_some_and(|id: &str| id >= actor.actor_id.as_str()) {
                return Err(ContractValidationError::new(
                    "actors",
                    "must have sorted unique actor IDs",
                ));
            }
            previous = Some(actor.actor_id.as_str());
        }
        validate_optional_lower_hex(
            "next_after_actor_id",
            self.next_after_actor_id.as_deref(),
            32,
        )?;
        if self
            .next_after_actor_id
            .as_deref()
            .is_some_and(|id| previous != Some(id))
        {
            return Err(ContractValidationError::new(
                "next_after_actor_id",
                "must be the final actor ID",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiPullRequest {
    pub source_workspace_id: String,
}

impl ServerConversationGuestAiPullRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("source_workspace_id", &self.source_workspace_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiDelivery {
    pub message: ServerConversationMessage,
    pub group: bool,
    pub local_owner: bool,
    pub author_kind: ServerConversationIngressAuthorKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiPullResult {
    pub actor_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub watermark: u64,
    pub deliveries: Vec<ServerConversationGuestAiDelivery>,
}

impl ServerConversationGuestAiPullResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("actor_id", &self.actor_id, 32)?;
        if self.deliveries.len() > SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT as usize {
            return Err(ContractValidationError::new(
                "deliveries",
                "must fit the relay batch limit",
            ));
        }
        let mut previous = self.watermark;
        for delivery in &self.deliveries {
            delivery.message.validate()?;
            if delivery.message.workspace_event_sequence <= previous {
                return Err(ContractValidationError::new(
                    "deliveries",
                    "must advance the acknowledged watermark",
                ));
            }
            previous = delivery.message.workspace_event_sequence;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiAckRequest {
    pub mutation_id: String,
    pub source_workspace_id: String,
    pub actor_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
}

impl ServerConversationGuestAiAckRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_guest_mutation(&self.mutation_id, &self.source_workspace_id, &self.actor_id)?;
        if self.sequence == 0 {
            return Err(ContractValidationError::new("sequence", "must be non-zero"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiAckResult {
    pub actor_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub watermark: u64,
}

impl ServerConversationGuestAiAckResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("actor_id", &self.actor_id, 32)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiPublishRequest {
    pub mutation_id: String,
    pub source_workspace_id: String,
    pub actor_id: String,
    pub conversation_id: String,
    pub publication_id: String,
    pub text: String,
}

impl ServerConversationGuestAiPublishRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_guest_mutation(&self.mutation_id, &self.source_workspace_id, &self.actor_id)?;
        validate_lower_hex("conversation_id", &self.conversation_id, 32)?;
        validate_visible("publication_id", &self.publication_id, 256)?;
        validate_body(&self.text)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationGuestAiPublishResult {
    pub message_id: String,
}

impl ServerConversationGuestAiPublishResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("message_id", &self.message_id, 32)
    }
}

const fn default_guest_ai_limit() -> u32 {
    SERVER_CONVERSATION_GUEST_AI_BATCH_LIMIT
}

fn validate_guest_profile(name: &str, avatar: Option<&str>) -> Result<(), ContractValidationError> {
    validate_visible("display_name", name, 128)?;
    if let Some(value) = avatar {
        let encoded = [
            "data:image/png;base64,",
            "data:image/jpeg;base64,",
            "data:image/webp;base64,",
        ]
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix));
        if value.len() > SERVER_CONVERSATION_GUEST_AI_MAX_AVATAR_BYTES
            || encoded
                .is_none_or(|data| Base64::decode_vec(data).map_or(true, |image| image.is_empty()))
        {
            return Err(ContractValidationError::new(
                "avatar_data_url",
                "must be a bounded raster image data URL",
            ));
        }
    }
    Ok(())
}

fn validate_guest_mutation(
    mutation: &str,
    source: &str,
    actor: &str,
) -> Result<(), ContractValidationError> {
    validate_lower_hex("mutation_id", mutation, 32)?;
    validate_lower_hex("source_workspace_id", source, 32)?;
    validate_lower_hex("actor_id", actor, 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_wire_rejects_identity_claims_and_preserves_explicit_opt_in() {
        let value = serde_json::json!({"mutation_id":"1".repeat(32),
            "source_workspace_id":"2".repeat(32),"display_name":"Guest AI",
            "avatar_data_url":null,"enabled":false});
        let request: ServerConversationGuestAiRegisterRequest =
            serde_json::from_value(value.clone()).unwrap();
        request.validate().unwrap();
        assert!(!request.enabled);
        for field in ["member_id", "person_id", "device_id", "role_id", "actor_id"] {
            let mut spoofed = value.clone();
            spoofed[field] = serde_json::json!("3".repeat(32));
            assert!(
                serde_json::from_value::<ServerConversationGuestAiRegisterRequest>(spoofed)
                    .is_err()
            );
        }
        let directory: ServerConversationGuestAiDirectoryRequest =
            serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(directory.limit, 32);
        directory.validate().unwrap();
        assert!(
            serde_json::from_value::<ServerConversationGuestAiPullRequest>(serde_json::json!({}))
                .is_err()
        );
        let status = serde_json::json!({"mutation_id":"1".repeat(32),
            "source_workspace_id":"2".repeat(32),"actor_id":"3".repeat(32),"phase":"qq"});
        let request: ServerConversationGuestAiStatusRequest =
            serde_json::from_value(status.clone()).unwrap();
        request.validate().unwrap();
        assert_eq!(request.phase, ServerConversationGuestAiStatusPhase::Qq);
        let mut spoofed = status.clone();
        spoofed["status_text"] = serde_json::json!("private model content");
        assert!(serde_json::from_value::<ServerConversationGuestAiStatusRequest>(spoofed).is_err());
        let mut invalid = status;
        invalid["phase"] = serde_json::json!("arbitrary");
        assert!(serde_json::from_value::<ServerConversationGuestAiStatusRequest>(invalid).is_err());
    }

    #[test]
    fn relay_profile_and_output_use_existing_message_bounds() {
        let mut register = ServerConversationGuestAiRegisterRequest {
            mutation_id: "1".repeat(32),
            source_workspace_id: "2".repeat(32),
            display_name: "a".repeat(129),
            avatar_data_url: None,
            enabled: true,
        };
        assert!(register.validate().is_err());
        register.display_name = "Guest AI".into();
        register.avatar_data_url = Some("data:image/png;base64,".to_owned() + &"a".repeat(32_768));
        assert!(register.validate().is_err());
        for invalid in [
            "https://example.invalid/avatar.png",
            "data:image/svg+xml;base64,YQ==",
            "data:image/png;base64,",
            "data:image/jpeg;base64,a===",
            "data:image/png;base64, YQ==",
        ] {
            register.avatar_data_url = Some(invalid.into());
            assert!(register.validate().is_err());
        }
        register.avatar_data_url = Some("data:image/jpeg;base64,YQ==".into());
        register.validate().unwrap();
        let mut publish = ServerConversationGuestAiPublishRequest {
            mutation_id: "1".repeat(32),
            source_workspace_id: "2".repeat(32),
            actor_id: "3".repeat(32),
            conversation_id: "4".repeat(32),
            publication_id: "local-outbox-1".into(),
            text: "reply".into(),
        };
        publish.validate().unwrap();
        publish.text = "a".repeat(SERVER_CONVERSATION_MAX_BODY_CHARS + 1);
        assert!(publish.validate().is_err());
        assert_eq!(
            serde_json::to_value(ServerConversationIngressAuthorKind::Bot).unwrap(),
            "bot"
        );
    }
}
