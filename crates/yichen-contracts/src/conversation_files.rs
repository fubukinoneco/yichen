//! Explicit Human file messages. The image-only content-v1 vocabulary is unchanged.
use serde::{Deserialize, Serialize};

use crate::{
    ContractValidationError, ConversationMediaPublicationV1, ConversationMediaRefV1,
    PdiRelayScopeV1, ServerConversationMessage, ServerConversationMessageTarget,
    ServerConversationThreadSummary,
};

pub const CONVERSATION_FILES_CAPABILITY: &str = "conversation.files.v1";
pub const CONVERSATION_FILE_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const CONVERSATION_FILE_MAX_REFERENCES: usize = 4;
pub const CONVERSATION_FILE_CAPABILITIES_ACTION: &str = "conversation.file_capabilities_v1";
pub const CONVERSATION_FILE_PREPARE_ACTION: &str = "conversation.file_prepare_v1";
pub const CONVERSATION_FILE_SEND_ACTION: &str = "conversation.file_message_send_v1";
pub const CONVERSATION_FILE_RECEIPT_ACTION: &str = "conversation.file_message_receipt_v1";
pub const CONVERSATION_FILE_METADATA_ACTION: &str = "conversation.file_metadata_v1";

pub fn mobile_conversation_file_operation(
    action: &str,
) -> Option<crate::MobileServerMemberOperationSpec> {
    let (action, effect, capability) = match action {
        CONVERSATION_FILE_CAPABILITIES_ACTION => (
            CONVERSATION_FILE_CAPABILITIES_ACTION,
            crate::RemoteRequestEffect::ReadOnly,
            "conversation.read",
        ),
        CONVERSATION_FILE_METADATA_ACTION => (
            CONVERSATION_FILE_METADATA_ACTION,
            crate::RemoteRequestEffect::ReadOnly,
            "conversation.read",
        ),
        CONVERSATION_FILE_RECEIPT_ACTION => (
            CONVERSATION_FILE_RECEIPT_ACTION,
            crate::RemoteRequestEffect::ReadOnly,
            "conversation.read",
        ),
        CONVERSATION_FILE_PREPARE_ACTION => (
            CONVERSATION_FILE_PREPARE_ACTION,
            crate::RemoteRequestEffect::Mutation,
            "conversation.write",
        ),
        CONVERSATION_FILE_SEND_ACTION => (
            CONVERSATION_FILE_SEND_ACTION,
            crate::RemoteRequestEffect::Mutation,
            "conversation.write",
        ),
        _ => return None,
    };
    Some(crate::MobileServerMemberOperationSpec {
        action,
        content_id: "server.conversation",
        kind: crate::MobileOperationKind::Capability,
        effect,
        required_capability: capability,
        recovery: if effect == crate::RemoteRequestEffect::ReadOnly {
            crate::MobileOperationRecovery::ReadOnlyOnce
        } else {
            crate::MobileOperationRecovery::NeverReplay
        },
    })
}

macro_rules! wire {
    ($item:item) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
        #[cfg_attr(feature = "typescript", ts(export))]
        #[serde(deny_unknown_fields)]
        $item
    };
}

wire! { pub struct ConversationFileRefV1 {
    pub version: u16,
    pub file_id: String,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub mime_type: String,
} }
wire! { pub struct ConversationFileAttachmentV1 {
    pub file_ref: ConversationFileRefV1,
    pub display_name: String,
} }
wire! { pub struct ConversationFileUploadBindingV1 {
    pub version: u16,
    pub scope: PdiRelayScopeV1,
    pub conversation_id: String,
    pub publication: ConversationMediaPublicationV1,
    pub file_ref: ConversationFileRefV1,
} }
wire! { pub struct ConversationFileDownloadBindingV1 {
    pub version: u16,
    pub scope: PdiRelayScopeV1,
    pub conversation_id: String,
    pub message_id: String,
    pub file_ref: ConversationFileRefV1,
} }
wire! { pub struct ConversationFilesCapabilitiesV1 {
    pub version: u16,
    pub capability: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_file_bytes: u64,
    pub max_files: u32,
} }
impl Default for ConversationFilesCapabilitiesV1 {
    fn default() -> Self {
        Self {
            version: 1,
            capability: CONVERSATION_FILES_CAPABILITY.into(),
            max_file_bytes: CONVERSATION_FILE_MAX_BYTES,
            max_files: CONVERSATION_FILE_MAX_REFERENCES as u32,
        }
    }
}

wire! { pub struct ServerConversationFilePrepareArgumentsV1 {
    pub mutation_id: String,
    pub target: ServerConversationMessageTarget,
} }
wire! { pub struct PersonalConversationFilePrepareArgumentsV1 {
    pub conversation_id: String,
} }
wire! { pub struct ConversationFilePrepareResultV1 {
    pub version: u16,
    pub conversation_id: String,
} }
wire! { pub struct ServerConversationFileSendArgumentsV1 {
    pub mutation_id: String,
    pub target: ServerConversationMessageTarget,
    pub reply_to_message_id: Option<String>,
    pub text: String,
    pub files: Vec<ConversationFileAttachmentV1>,
} }
wire! { pub struct ServerConversationFileMessageSendRequestV1 {
    pub version: u16,
    pub request: crate::ServerConversationMessageSendRequest,
    pub files: Vec<ConversationFileAttachmentV1>,
} }
wire! { pub struct PersonalConversationFilePublishArgumentsV1 {
    pub conversation_id: String,
    pub mutation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<String>,
    pub text: String,
    pub files: Vec<ConversationFileAttachmentV1>,
} }
wire! { pub struct ConversationFileReceiptArgumentsV1 {
    pub mutation_id: String,
    pub request_fingerprint: String,
} }
wire! { pub struct ConversationFileMetadataArgumentsV1 {
    pub conversation_id: String,
    pub message_ids: Vec<String>,
} }
wire! { pub struct ConversationFileMessageMetadataV1 {
    pub message_id: String,
    pub files: Vec<ConversationFileAttachmentV1>,
} }
wire! { pub struct ConversationFileMetadataPageV1 {
    pub version: u16,
    pub conversation_id: String,
    pub messages: Vec<ConversationFileMessageMetadataV1>,
} }
wire! { pub struct ServerConversationFileMessageSendResultV1 {
    pub version: u16,
    pub thread: ServerConversationThreadSummary,
    pub message: ServerConversationMessage,
    pub files: Vec<ConversationFileAttachmentV1>,
} }
wire! { pub struct ServerConversationFileMessageReceiptV1 {
    pub version: u16,
    pub mutation_id: String,
    pub request_fingerprint: String,
    pub result: Option<ServerConversationFileMessageSendResultV1>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
} }
wire! { pub struct NativeConversationFilePrepareRequestV1 {
    pub item_refs: Vec<String>,
} }
wire! { pub struct NativeConversationFilePrepareResultV1 {
    pub version: u16,
    pub files: Vec<ConversationFileAttachmentV1>,
} }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ConversationFileScopeV1 {
    Personal,
    Server,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationDownloadReferenceV1 {
    File { file_ref: ConversationFileRefV1 },
    Image { media_ref: ConversationMediaRefV1 },
}
wire! { pub struct NativeConversationFileDownloadRequestV1 {
    pub workspace_id: String,
    pub scope: ConversationFileScopeV1,
    pub conversation_id: String,
    pub message_id: String,
    pub reference: ConversationDownloadReferenceV1,
} }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ConversationFileDownloadStatusV1 {
    Saved,
    Cancelled,
}
wire! { pub struct NativeConversationFileDownloadResultV1 {
    pub version: u16,
    pub status: ConversationFileDownloadStatusV1,
    pub file_name: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub byte_length: Option<u64>,
} }

impl ConversationFileRefV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        hex("file_id", &self.file_id, 32)?;
        hex("sha256", &self.sha256, 64)?;
        if self.byte_length > CONVERSATION_FILE_MAX_BYTES
            || self.mime_type.len() > 127
            || !self.mime_type.is_ascii()
            || !self.mime_type.contains('/')
            || self.mime_type.bytes().any(|b| b <= b' ' || b == 127)
        {
            return Err(invalid("file_ref", "requires a bounded file descriptor"));
        }
        Ok(())
    }
}
impl ConversationFileAttachmentV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.file_ref.validate()?;
        if self.display_name.trim().is_empty()
            || self.display_name.chars().count() > 255
            || self.display_name.chars().any(char::is_control)
        {
            return Err(invalid(
                "display_name",
                "requires a visible bounded file name",
            ));
        }
        Ok(())
    }
}
impl ConversationFileUploadBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.scope.validate()?;
        hex("conversation_id", &self.conversation_id, 32)?;
        self.file_ref.validate()?;
        match &self.publication {
            ConversationMediaPublicationV1::Human { mutation_id } => {
                hex("mutation_id", mutation_id, 32)
            }
            _ => Err(invalid(
                "publication",
                "file publication is an explicit Human action",
            )),
        }
    }
}
impl ConversationFileDownloadBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.scope.validate()?;
        hex("conversation_id", &self.conversation_id, 32)?;
        hex("message_id", &self.message_id, 32)?;
        self.file_ref.validate()
    }
}
pub fn conversation_file_legacy_body(
    text: &str,
    files: &[ConversationFileAttachmentV1],
) -> Result<String, ContractValidationError> {
    if files.is_empty() || files.len() > CONVERSATION_FILE_MAX_REFERENCES {
        return Err(invalid("files", "requires one to four file references"));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut parts = if text.trim().is_empty() {
        Vec::new()
    } else {
        vec![text.to_owned()]
    };
    for file in files {
        file.validate()?;
        if !ids.insert(&file.file_ref.file_id) {
            return Err(invalid("files", "requires distinct file references"));
        }
        parts.push(format!("[\u{6587}\u{4ef6}\u{ff1a}{}]", file.display_name));
    }
    let body = parts.join("\n");
    if body.chars().count() > crate::SERVER_CONVERSATION_MAX_BODY_CHARS
        || body.len() > crate::SERVER_CONVERSATION_MAX_BODY_BYTES
    {
        return Err(invalid(
            "text",
            "must fit the existing conversation body limit",
        ));
    }
    Ok(body)
}

fn version(value: u16) -> Result<(), ContractValidationError> {
    if value == 1 {
        Ok(())
    } else {
        Err(invalid("version", "requires file protocol version one"))
    }
}
fn hex(field: &'static str, value: &str, length: usize) -> Result<(), ContractValidationError> {
    if value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(invalid(
            field,
            "requires a lowercase hexadecimal identifier",
        ))
    }
}
fn invalid(field: &'static str, message: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> ConversationFileAttachmentV1 {
        ConversationFileAttachmentV1 {
            file_ref: ConversationFileRefV1 {
                version: 1,
                file_id: "a".repeat(32),
                sha256: "b".repeat(64),
                byte_length: 0,
                mime_type: "application/octet-stream".into(),
            },
            display_name: "README".into(),
        }
    }

    #[test]
    fn conversation_file_descriptor_is_opaque_and_keeps_legacy_text_outside_content_v1() {
        let attachment = file();
        attachment.validate().unwrap();
        let value = serde_json::to_value(&attachment.file_ref).unwrap();
        assert!(value.get("width").is_none());
        assert!(value.get("height").is_none());
        assert!(value.get("animated").is_none());
        assert!(serde_json::from_value::<crate::ConversationMediaRefV1>(value).is_err());
        assert_eq!(
            conversation_file_legacy_body("caption", &[attachment]).unwrap(),
            "caption\n[\u{6587}\u{4ef6}\u{ff1a}README]"
        );
    }

    #[test]
    fn conversation_file_limits_are_independent_and_do_not_grant_ai_publication() {
        let mut attachment = file();
        attachment.file_ref.byte_length = CONVERSATION_FILE_MAX_BYTES;
        attachment.validate().unwrap();
        attachment.file_ref.byte_length += 1;
        assert!(attachment.validate().is_err());
        let attachment = file();
        assert!(conversation_file_legacy_body("", &[]).is_err());
        assert!(
            conversation_file_legacy_body("", &[attachment.clone(), attachment.clone()]).is_err()
        );
        let mut binding = ConversationFileUploadBindingV1 {
            version: 1,
            scope: crate::PdiRelayScopeV1::Personal {
                workspace_id: "source-workspace".into(),
            },
            conversation_id: "c".repeat(32),
            publication: ConversationMediaPublicationV1::Human {
                mutation_id: "d".repeat(32),
            },
            file_ref: attachment.file_ref,
        };
        binding.validate().unwrap();
        binding.publication = ConversationMediaPublicationV1::NativeReply {
            response_id: "e".repeat(32),
        };
        assert!(binding.validate().is_err());
    }
}
