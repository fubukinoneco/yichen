//! Opt-in Windows guest Framework content. The legacy guest relay and the
//! Android/PDI operation manifests retain their original wire vocabulary.
use serde::{Deserialize, Serialize};

use crate::{
    ContractValidationError, ConversationContentV1, ServerConversationGuestAiPublishRequest,
};

pub const CONVERSATION_GUEST_MEDIA_CAPABILITY: &str = "conversation.guest-media.v1";
pub const CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION: &str =
    "conversation.guest_media_capabilities_v1";
pub const CONVERSATION_GUEST_MEDIA_SOURCE_ACTION: &str = "conversation.guest_media_source_v1";
pub const CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION: &str = "conversation.guest_media_publish_v1";
pub const CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION: &str = "conversation.guest_media_receipt_v1";

pub fn windows_conversation_guest_media_operation(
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
    fn opt_in_actions_are_not_added_to_android_or_pdi_vocabulary() {
        for action in [
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
        ] {
            let spec = windows_conversation_guest_media_operation(action).unwrap();
            assert_eq!(spec.content_id, "server.conversation");
            assert!(crate::mobile_conversation_content_operation(action).is_none());
            assert!(crate::mobile_conversation_file_operation(action).is_none());
        }
        assert_eq!(
            windows_conversation_guest_media_operation(CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION)
                .unwrap()
                .recovery,
            crate::MobileOperationRecovery::NeverReplay
        );
        assert!(
            windows_conversation_guest_media_operation("conversation.guest_ai_publish").is_none()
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
