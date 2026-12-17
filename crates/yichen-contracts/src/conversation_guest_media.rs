//! Opt-in Server guest Framework content. The legacy Desktop guest relay and
//! the Human and PDI operation manifests retain their original wire vocabulary.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    ContractValidationError, ConversationContentV1, ServerConversationGuestAiPublishRequest,
};

pub const CONVERSATION_GUEST_MEDIA_CAPABILITY: &str = "conversation.guest-media.v1";
pub const CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION: &str =
    "conversation.guest_media_capabilities_v1";
pub const CONVERSATION_GUEST_MEDIA_SOURCE_ACTION: &str = "conversation.guest_media_source_v1";
pub const CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION: &str = "conversation.guest_media_publish_v1";
pub const CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION: &str = "conversation.guest_media_receipt_v1";

/// A new multi-part GuestReply reuses the existing publication ID field.
/// Legacy IDs remain opaque; parsing this format never changes a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConversationGuestPublicationPartId<'a> {
    batch_key: &'a str,
    count: u16,
    ordinal: u16,
}

impl<'a> ConversationGuestPublicationPartId<'a> {
    pub fn parse(id: &'a str) -> Option<Self> {
        fn decimal(value: &str) -> Option<u16> {
            if value.is_empty()
                || value.len() > 2
                || (value.len() > 1 && value.starts_with('0'))
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            value.parse().ok()
        }

        let (batch_key, suffix) = id.strip_prefix("ycp1:")?.split_once(':')?;
        let (count, ordinal) = suffix.split_once(':')?;
        lower_hex("publication_id", batch_key, 32).ok()?;
        let (count, ordinal) = (decimal(count)?, decimal(ordinal)?);
        valid_batch_part(count, ordinal).then_some(Self {
            batch_key,
            count,
            ordinal,
        })
    }

    pub fn is_final(self) -> bool {
        self.ordinal + 1 == self.count
    }

    pub fn batch_ids(self) -> impl ExactSizeIterator<Item = String> + 'a {
        (0..self.count).map(move |ordinal| part_id(self.batch_key, self.count, ordinal))
    }

    /// Deterministic publisher key. The receiver scopes it to its own
    /// workspace and authenticated GuestReply actor and thread.
    pub fn for_response(response_id: &str, count: u16, ordinal: u16) -> Option<String> {
        if response_id.is_empty() || !valid_batch_part(count, ordinal) {
            return None;
        }
        let mut digest = Sha256::new();
        digest.update(b"yichen.server.guest-publication-parts.v1\0");
        digest.update(response_id.as_bytes());
        let hex = format!("{:x}", digest.finalize());
        Some(part_id(&hex[..32], count, ordinal))
    }
}

fn valid_batch_part(count: u16, ordinal: u16) -> bool {
    (2..=40).contains(&count) && ordinal < count
}

fn part_id(batch_key: &str, count: u16, ordinal: u16) -> String {
    format!("ycp1:{batch_key}:{count}:{ordinal}")
}

pub fn server_conversation_guest_media_operation(
    action: &str,
) -> Option<crate::MobileServerMemberOperationSpec> {
    use crate::{MobileOperationKind, MobileOperationRecovery, RemoteRequestEffect};
    let (action, effect, required_capability) = match action {
        CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION => (
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
            RemoteRequestEffect::ReadOnly,
            "conversation.read",
        ),
        CONVERSATION_GUEST_MEDIA_SOURCE_ACTION => (
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
            RemoteRequestEffect::ReadOnly,
            "conversation.read",
        ),
        CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION => (
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
            RemoteRequestEffect::ReadOnly,
            "conversation.read",
        ),
        CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION => (
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
            RemoteRequestEffect::Mutation,
            "conversation.write",
        ),
        _ => return None,
    };
    Some(crate::MobileServerMemberOperationSpec {
        action,
        content_id: "server.conversation",
        kind: MobileOperationKind::Capability,
        effect,
        required_capability,
        recovery: if effect == RemoteRequestEffect::ReadOnly {
            MobileOperationRecovery::ReadOnlyOnce
        } else {
            MobileOperationRecovery::NeverReplay
        },
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationGuestMediaCapabilitiesV1 {
    pub version: u16,
    pub capability: String,
}

impl Default for ConversationGuestMediaCapabilitiesV1 {
    fn default() -> Self {
        Self {
            version: 1,
            capability: CONVERSATION_GUEST_MEDIA_CAPABILITY.into(),
        }
    }
}
impl ConversationGuestMediaCapabilitiesV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        if self.capability != CONVERSATION_GUEST_MEDIA_CAPABILITY {
            return Err(invalid("capability"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationGuestMediaSourceRequestV1 {
    pub version: u16,
    pub source_workspace_id: String,
    pub actor_id: String,
    pub conversation_id: String,
    pub message_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub workspace_event_sequence: u64,
}
impl ConversationGuestMediaSourceRequestV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        for (key, value) in [
            ("source_workspace_id", &self.source_workspace_id),
            ("actor_id", &self.actor_id),
            ("conversation_id", &self.conversation_id),
            ("message_id", &self.message_id),
        ] {
            lower_hex(key, value, 32)?;
        }
        if self.workspace_event_sequence == 0 {
            return Err(invalid("workspace_event_sequence"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationGuestMediaSourceV1 {
    pub version: u16,
    pub request: ConversationGuestMediaSourceRequestV1,
    pub content: ConversationContentV1,
}
impl ConversationGuestMediaSourceV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.request.validate()?;
        self.content.validate_message()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationGuestMediaPublishRequestV1 {
    pub version: u16,
    pub mutation_id: String,
    pub source_workspace_id: String,
    pub actor_id: String,
    pub conversation_id: String,
    pub publication_id: String,
    pub text: String,
    pub content: ConversationContentV1,
}
impl ConversationGuestMediaPublishRequestV1 {
    pub fn legacy_request(&self) -> ServerConversationGuestAiPublishRequest {
        ServerConversationGuestAiPublishRequest {
            mutation_id: self.mutation_id.clone(),
            source_workspace_id: self.source_workspace_id.clone(),
            actor_id: self.actor_id.clone(),
            conversation_id: self.conversation_id.clone(),
            publication_id: self.publication_id.clone(),
            text: self.text.clone(),
        }
    }
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.legacy_request().validate()?;
        self.content.validate_message()?;
        if self.text != self.content.legacy_body() {
            return Err(invalid("content"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationGuestMediaReceiptRequestV1 {
    pub version: u16,
    pub source_workspace_id: String,
    pub actor_id: String,
    pub conversation_id: String,
    pub publication_id: String,
    pub content_sha256: String,
}
impl ConversationGuestMediaReceiptRequestV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        for (key, value) in [
            ("source_workspace_id", &self.source_workspace_id),
            ("actor_id", &self.actor_id),
            ("conversation_id", &self.conversation_id),
        ] {
            lower_hex(key, value, 32)?;
        }
        crate::validation::validate_identifier("publication_id", &self.publication_id)?;
        lower_hex("content_sha256", &self.content_sha256, 64)
    }
}

fn version(value: u16) -> Result<(), ContractValidationError> {
    if value == 1 {
        Ok(())
    } else {
        Err(invalid("version"))
    }
}
fn invalid(field: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, "invalid guest-media.v1 binding")
}
fn lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(invalid(field))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opt_in_actions_are_separate_from_the_human_content_and_file_contracts() {
        for action in [
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
        ] {
            let spec = server_conversation_guest_media_operation(action).unwrap();
            assert_eq!(spec.content_id, "server.conversation");
            assert!(crate::mobile_conversation_content_operation(action).is_none());
            assert!(crate::mobile_conversation_file_operation(action).is_none());
        }
        assert_eq!(
            server_conversation_guest_media_operation(CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION)
                .unwrap()
                .recovery,
            crate::MobileOperationRecovery::NeverReplay
        );
        assert!(
            server_conversation_guest_media_operation("conversation.guest_ai_publish").is_none()
        );
    }
    #[test]
    fn strict_probe_and_publication_projection_reject_silent_media_loss() {
        assert!(
            ConversationGuestMediaCapabilitiesV1::default()
                .validate()
                .is_ok()
        );
        assert!(serde_json::from_value::<ConversationGuestMediaCapabilitiesV1>(serde_json::json!({"version":1,"capability":CONVERSATION_GUEST_MEDIA_CAPABILITY,"enabled":true})).is_err());
        let mut request = ConversationGuestMediaPublishRequestV1 {
            version: 1,
            mutation_id: "a".repeat(32),
            source_workspace_id: "b".repeat(32),
            actor_id: "c".repeat(32),
            conversation_id: "d".repeat(32),
            publication_id: "publication:1".into(),
            text: "hello".into(),
            content: ConversationContentV1::from_legacy_text(&"e".repeat(32), "hello"),
        };
        request.validate().unwrap();
        request.text = "dropped content".into();
        assert!(request.validate().is_err());
        request.text = "hello".into();
        request.version = 2;
        assert!(request.validate().is_err());
    }

    #[test]
    fn guest_media_preserves_human_wire_and_rejects_personal_or_file_escalation() {
        use crate::*;
        assert_eq!(
            serde_json::to_string(&ConversationMediaPublicationV1::Human {
                mutation_id: "a".repeat(32)
            })
            .unwrap(),
            format!(
                "{{\"kind\":\"human\",\"mutation_id\":\"{}\"}}",
                "a".repeat(32)
            )
        );
        assert_eq!(
            serde_json::to_string(&ConversationMediaPublicationV1::NativeReply {
                response_id: "response:1".into()
            })
            .unwrap(),
            "{\"kind\":\"native_reply\",\"response_id\":\"response:1\"}"
        );
        let publication = ConversationMediaPublicationV1::GuestReply {
            source_workspace_id: "a".repeat(32),
            actor_id: "b".repeat(32),
            publication_id: "publication:1".into(),
        };
        let mut image = ConversationMediaUploadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Server {
                server_id: "c".repeat(32),
                workspace_id: "d".repeat(32),
            },
            conversation_id: "e".repeat(32),
            publication: publication.clone(),
            media_ref: ConversationMediaRefV1 {
                version: 1,
                media_id: "f".repeat(32),
                sha256: "1".repeat(64),
                byte_length: 1,
                mime_type: "image/png".into(),
                width: 1,
                height: 1,
                animated: false,
            },
        };
        image.validate().unwrap();
        let file = ConversationFileUploadBindingV1 {
            version: 1,
            scope: image.scope.clone(),
            conversation_id: image.conversation_id.clone(),
            publication,
            file_ref: ConversationFileRefV1 {
                version: 1,
                file_id: "2".repeat(32),
                sha256: "3".repeat(64),
                byte_length: 1,
                mime_type: "application/octet-stream".into(),
            },
        };
        assert!(
            file.validate().is_err(),
            "guest output is not a Human ordinary-file grant"
        );
        image.scope = PdiRelayScopeV1::Personal {
            workspace_id: "personal".into(),
        };
        assert!(
            image.validate().is_err(),
            "guest media must not impersonate personal/PDI output"
        );
    }
}
