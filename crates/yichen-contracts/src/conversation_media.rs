//! Versioned conversation content. References describe an immutable Host-owned
//! snapshot; possession of a reference never grants access to its bytes.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    ContractValidationError, PdiDeliveryRefV1, PdiRelayScopeV1, ServerConversationMessage,
    ServerConversationMessageSendRequest, ServerConversationThreadSummary,
};

pub const CONVERSATION_CONTENT_VERSION: u16 = 1;
pub const CONVERSATION_CONTENT_CAPABILITY: &str = "conversation.media.v1";
pub const CONVERSATION_CONTENT_CAPABILITIES_ACTION: &str = "conversation.content_capabilities";
pub const CONVERSATION_CONTENT_MESSAGES_ACTION: &str = "conversation.content_messages_list_v1";
pub const CONVERSATION_CONTENT_SEND_ACTION: &str = "conversation.content_message_send_v1";
pub const CONVERSATION_CONTENT_RECEIPT_ACTION: &str = "conversation.content_message_receipt_v1";
pub const CONVERSATION_CONTENT_PREPARE_ACTION: &str = "conversation.content_prepare_v1";

/// Additive content vocabulary; the original fixed 21-operation manifest is
/// unchanged and is not treated as authentication or an implicit media grant.
pub fn mobile_conversation_content_operation(
    action: &str,
) -> Option<crate::MobileServerMemberOperationSpec> {
    let (effect, capability) = match action {
        CONVERSATION_CONTENT_CAPABILITIES_ACTION
        | CONVERSATION_CONTENT_MESSAGES_ACTION
        | CONVERSATION_CONTENT_RECEIPT_ACTION => {
            (crate::RemoteRequestEffect::ReadOnly, "conversation.read")
        }
        CONVERSATION_CONTENT_SEND_ACTION | CONVERSATION_CONTENT_PREPARE_ACTION => {
            (crate::RemoteRequestEffect::Mutation, "conversation.write")
        }
        _ => return None,
    };
    let stable_action = match action {
        CONVERSATION_CONTENT_CAPABILITIES_ACTION => CONVERSATION_CONTENT_CAPABILITIES_ACTION,
        CONVERSATION_CONTENT_MESSAGES_ACTION => CONVERSATION_CONTENT_MESSAGES_ACTION,
        CONVERSATION_CONTENT_RECEIPT_ACTION => CONVERSATION_CONTENT_RECEIPT_ACTION,
        CONVERSATION_CONTENT_SEND_ACTION => CONVERSATION_CONTENT_SEND_ACTION,
        CONVERSATION_CONTENT_PREPARE_ACTION => CONVERSATION_CONTENT_PREPARE_ACTION,
        _ => return None,
    };
    Some(crate::MobileServerMemberOperationSpec {
        action: stable_action,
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
pub const CONVERSATION_MEDIA_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const CONVERSATION_MEDIA_MAX_PARTS: usize = 40;
pub const CONVERSATION_MEDIA_MAX_IMAGES: usize = 4;
pub const CONVERSATION_CONTENT_MAX_BYTES: usize = 160_000;
pub const CONVERSATION_MEDIA_SMALL_STATIC_MAX_BYTES: u64 = 512 * 1024;
pub const CONVERSATION_MEDIA_SMALL_ANIMATED_MAX_BYTES: u64 = 1024 * 1024;
pub const CONVERSATION_MEDIA_MIME_TYPES: [&str; 4] =
    ["image/gif", "image/jpeg", "image/png", "image/webp"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationMediaRefV1 {
    pub version: u16,
    pub media_id: String,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub animated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ConversationMemeVariantV1 {
    Small,
    Original,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationMemeMetadataV1 {
    pub id: String,
    pub category: String,
    pub tags: Vec<String>,
    pub variant: ConversationMemeVariantV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationStickerMetadataV1 {
    pub id: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationAttachmentMetadataV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meme: Option<ConversationMemeMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker: Option<ConversationStickerMetadataV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationContentAttachmentV1 {
    pub media_ref: ConversationMediaRefV1,
    pub display_name: String,
    pub metadata: ConversationAttachmentMetadataV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationContentPartV1 {
    Text {
        part_id: String,
        text: String,
    },
    Attachment {
        part_id: String,
        attachment: ConversationContentAttachmentV1,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationContentV1 {
    pub version: u16,
    pub parts: Vec<ConversationContentPartV1>,
}

/// Independently versioned content readback for one already issued delivery.
/// The original event/delivery signatures and hashes are retained unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiIssuedContentEventSourceV1 {
    pub version: u16,
    pub source: crate::PdiIssuedEventSourceV3,
    pub content: ConversationContentV1,
}

impl PdiIssuedContentEventSourceV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.source.validate()?;
        self.content.validate_message()?;
        if self.source.event.text != self.content.legacy_body() {
            return Err(invalid(
                "content",
                "must retain the original issued event text projection",
            ));
        }
        Ok(())
    }
}

/// Uploads for an AI are limited to an already accepted original delivery.
/// Human uploads use the original send intent and current thread membership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationMediaPublicationV1 {
    Human {
        mutation_id: String,
    },
    AiReply {
        publication_id: String,
        delivery: PdiDeliveryRefV1,
    },
    /// Only the existing native Framework outbox owner may admit this kind.
    /// Network Human/PDI upload authorities reject it.
    NativeReply {
        response_id: String,
    },
    /// Independently probed Windows guest relay, never a PDI/Host identity.
    GuestReply {
        source_workspace_id: String,
        actor_id: String,
        publication_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationMediaUploadBindingV1 {
    pub version: u16,
    pub scope: PdiRelayScopeV1,
    pub conversation_id: String,
    pub publication: ConversationMediaPublicationV1,
    pub media_ref: ConversationMediaRefV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationMediaDownloadBindingV1 {
    pub version: u16,
    pub scope: PdiRelayScopeV1,
    pub conversation_id: String,
    pub message_id: String,
    pub media_ref: ConversationMediaRefV1,
}

/// The existing legacy Framework projection has its own 64-hex conversation
/// namespace. It is never resolved through the Personal/Server PG thread store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct FrameworkConversationMediaDownloadBindingV1 {
    pub version: u16,
    pub scope: PdiRelayScopeV1,
    pub conversation_id: String,
    pub message_id: String,
    pub media_ref: ConversationMediaRefV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "direction", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConversationMediaTransferBindingV1 {
    Upload {
        binding: ConversationMediaUploadBindingV1,
    },
    Download {
        binding: ConversationMediaDownloadBindingV1,
    },
    FrameworkDownload {
        binding: FrameworkConversationMediaDownloadBindingV1,
    },
    FileUpload {
        binding: crate::ConversationFileUploadBindingV1,
    },
    FileDownload {
        binding: crate::ConversationFileDownloadBindingV1,
    },
}

/// Borrowed immutable byte identity. Image metadata remains image-only and is
/// never invented for a file carried by the original transfer domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationTransferBlobRef<'a> {
    Image(&'a ConversationMediaRefV1),
    File(&'a crate::ConversationFileRefV1),
}

impl<'a> ConversationTransferBlobRef<'a> {
    pub fn validate(self) -> Result<(), ContractValidationError> {
        match self {
            Self::Image(media) => media.validate(),
            Self::File(file) => file.validate(),
        }
    }
    pub fn id(self) -> &'a str {
        match self {
            Self::Image(media) => &media.media_id,
            Self::File(file) => &file.file_id,
        }
    }
    pub fn sha256(self) -> &'a str {
        match self {
            Self::Image(media) => &media.sha256,
            Self::File(file) => &file.sha256,
        }
    }
    pub fn byte_length(self) -> u64 {
        match self {
            Self::Image(media) => media.byte_length,
            Self::File(file) => file.byte_length,
        }
    }
    pub fn mime_type(self) -> &'a str {
        match self {
            Self::Image(media) => &media.mime_type,
            Self::File(file) => &file.mime_type,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentMessageV1 {
    pub message: ServerConversationMessage,
    pub content: ConversationContentV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentMessageSendRequestV1 {
    pub version: u16,
    pub request: ServerConversationMessageSendRequest,
    pub content: ConversationContentV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentPrepareRequestV1 {
    pub version: u16,
    pub session: crate::ServerConversationSessionRequest,
    pub mutation_id: String,
    pub target: crate::ServerConversationMessageTarget,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentPrepareResultV1 {
    pub version: u16,
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentMessageSendResultV1 {
    pub version: u16,
    pub thread: ServerConversationThreadSummary,
    pub message: ServerConversationContentMessageV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentMessagePageV1 {
    pub version: u16,
    pub thread_id: String,
    pub messages: Vec<ServerConversationContentMessageV1>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_before_thread_sequence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ServerConversationContentMessageReceiptV1 {
    pub version: u16,
    pub mutation_id: String,
    pub request_fingerprint: String,
    pub result: Option<ServerConversationContentMessageSendResultV1>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiConversationContentOutputV1 {
    pub version: u16,
    pub content: ConversationContentV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationContentCapabilitiesV1 {
    pub version: u16,
    pub capability: String,
    pub mime_types: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_media_bytes: u64,
    pub max_images: u32,
    pub max_parts: u32,
}

impl Default for ConversationContentCapabilitiesV1 {
    fn default() -> Self {
        Self {
            version: 1,
            capability: CONVERSATION_CONTENT_CAPABILITY.into(),
            mime_types: CONVERSATION_MEDIA_MIME_TYPES
                .into_iter()
                .map(str::to_owned)
                .collect(),
            max_media_bytes: CONVERSATION_MEDIA_MAX_BYTES,
            max_images: CONVERSATION_MEDIA_MAX_IMAGES as u32,
            max_parts: CONVERSATION_MEDIA_MAX_PARTS as u32,
        }
    }
}

impl ConversationMediaRefV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        lower_hex("media_id", &self.media_id, 32)?;
        lower_hex("sha256", &self.sha256, 64)?;
        if self.byte_length == 0
            || self.byte_length > CONVERSATION_MEDIA_MAX_BYTES
            || !CONVERSATION_MEDIA_MIME_TYPES.contains(&self.mime_type.as_str())
            || self.width == 0
            || self.height == 0
            || self.width > 16_384
            || self.height > 16_384
            || u64::from(self.width) * u64::from(self.height) > 64 * 1024 * 1024
            || (self.animated && self.mime_type == "image/jpeg")
        {
            return Err(invalid(
                "media_ref",
                "requires a bounded supported raster image",
            ));
        }
        Ok(())
    }
}

impl ConversationContentAttachmentV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.media_ref.validate()?;
        visible("display_name", &self.display_name, 255)?;
        if self.metadata.meme.is_some() && self.metadata.sticker.is_some() {
            return Err(invalid(
                "metadata",
                "meme and sticker are mutually exclusive",
            ));
        }
        if let Some(sticker) = &self.metadata.sticker {
            crate::validation::validate_identifier("sticker.id", &sticker.id)?;
            if sticker.tags.is_empty() || sticker.tags.len() > 64 {
                return Err(invalid(
                    "sticker.tags",
                    "requires one to sixty-four static tags",
                ));
            }
            let mut tags = BTreeSet::new();
            for tag in &sticker.tags {
                visible("sticker.tags", tag, 32)?;
                if tag.trim() != tag || !tags.insert(tag) {
                    return Err(invalid(
                        "sticker.tags",
                        "requires trimmed unique static tags",
                    ));
                }
            }
        }
        if let Some(meme) = &self.metadata.meme {
            visible("meme.id", &meme.id, 128)?;
            visible("meme.category", &meme.category, 32)?;
            if meme.tags.len() > 64 {
                return Err(invalid("meme.tags", "exceeds the shared static tag budget"));
            }
            let mut tags = BTreeSet::new();
            for tag in &meme.tags {
                visible("meme.tags", tag, 32)?;
                if !tags.insert(tag) {
                    return Err(invalid("meme.tags", "requires unique tags"));
                }
            }
        }
        if self.metadata.sticker.is_some()
            || self
                .metadata
                .meme
                .as_ref()
                .is_some_and(|meme| meme.variant == ConversationMemeVariantV1::Small)
        {
            let (edge, bytes) = if self.media_ref.animated {
                (320, CONVERSATION_MEDIA_SMALL_ANIMATED_MAX_BYTES)
            } else {
                (512, CONVERSATION_MEDIA_SMALL_STATIC_MAX_BYTES)
            };
            if self.media_ref.width > edge
                || self.media_ref.height > edge
                || self.media_ref.byte_length > bytes
            {
                return Err(invalid(
                    "metadata",
                    "small must fit the negotiated derivative budget",
                ));
            }
        }
        if serde_json::to_vec(&self.metadata)
            .map_err(|_| invalid("metadata", "cannot serialize"))?
            .len()
            > 16_000
        {
            return Err(invalid(
                "metadata",
                "exceeds the bounded static metadata budget",
            ));
        }
        Ok(())
    }
}

impl ConversationContentV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        if self.parts.is_empty() || self.parts.len() > CONVERSATION_MEDIA_MAX_PARTS {
            return Err(invalid(
                "parts",
                "requires a bounded non-empty ordered message",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut images = 0;
        for part in &self.parts {
            let id = match part {
                ConversationContentPartV1::Text { part_id, text } => {
                    if text.is_empty() {
                        return Err(invalid("text", "must not be empty"));
                    }
                    part_id
                }
                ConversationContentPartV1::Attachment {
                    part_id,
                    attachment,
                } => {
                    attachment.validate()?;
                    images += 1;
                    part_id
                }
            };
            crate::validation::validate_identifier("part_id", id)?;
            if !ids.insert(id) {
                return Err(invalid(
                    "part_id",
                    "requires unique ordered part identifiers",
                ));
            }
        }
        let projection = self.legacy_body();
        if images > CONVERSATION_MEDIA_MAX_IMAGES
            || projection.trim().is_empty()
            || serde_json::to_vec(self)
                .map_err(|_| invalid("content", "cannot serialize"))?
                .len()
                > CONVERSATION_CONTENT_MAX_BYTES
        {
            return Err(invalid(
                "content",
                "must fit the existing public-output and image budgets",
            ));
        }
        Ok(())
    }

    /// Readable legacy projection, not a claim that an old client rendered media.
    pub fn legacy_body(&self) -> String {
        self.parts
            .iter()
            .map(|part| match part {
                ConversationContentPartV1::Text { text, .. } => text.clone(),
                ConversationContentPartV1::Attachment { attachment, .. } => {
                    match &attachment.metadata.meme {
                        Some(meme) => format!(
                            "[\u{8868}\u{60c5}\u{5305}\u{ff1a}{}\u{ff1b}{}]",
                            meme.category, meme.id
                        ),
                        None => match &attachment.metadata.sticker {
                            Some(sticker) => format!(
                                "[\u{8868}\u{60c5}\u{5305}\u{ff1a}{}]",
                                sticker.tags.join("\u{ff1b}")
                            ),
                            None => {
                                format!("[\u{56fe}\u{7247}\u{ff1a}{}]", attachment.display_name)
                            }
                        },
                    }
                }
            })
            .collect()
    }

    pub fn fingerprint(&self) -> Result<String, ContractValidationError> {
        self.validate()?;
        crate::pdi_relay_canonical_sha256(&("yichen.conversation.content.v1", self))
    }

    pub fn from_legacy_text(message_id: &str, text: &str) -> Self {
        Self {
            version: 1,
            parts: vec![ConversationContentPartV1::Text {
                part_id: format!("legacy-{message_id}"),
                text: text.to_owned(),
            }],
        }
    }

    pub fn validate_message(&self) -> Result<(), ContractValidationError> {
        self.validate()?;
        let projection = self.legacy_body();
        if projection.len() > 16_000 || projection.encode_utf16().count() > 4_000 {
            return Err(invalid(
                "content",
                "must fit the existing single-message bounds",
            ));
        }
        Ok(())
    }

    /// One publication may retain the existing long-output segmentation. All
    /// segments are committed together, so another publication cannot interleave.
    pub fn message_segments(&self) -> Result<Vec<Self>, ContractValidationError> {
        self.validate()?;
        let mut segments = Vec::new();
        let mut parts = Vec::new();
        let mut used = 0;
        for part in &self.parts {
            match part {
                ConversationContentPartV1::Text { part_id, text } => {
                    let mut chunk = String::new();
                    let mut chunk_index = 0;
                    for ch in text.chars() {
                        if used + ch.len_utf16() > 4_000 {
                            if !chunk.is_empty() {
                                parts.push(ConversationContentPartV1::Text {
                                    part_id: segment_part_id(part_id, chunk_index)?,
                                    text: std::mem::take(&mut chunk),
                                });
                                chunk_index += 1;
                            }
                            push_segment(&mut segments, &mut parts)?;
                            used = 0;
                        }
                        chunk.push(ch);
                        used += ch.len_utf16();
                    }
                    if !chunk.is_empty() {
                        parts.push(ConversationContentPartV1::Text {
                            part_id: segment_part_id(part_id, chunk_index)?,
                            text: chunk,
                        });
                    }
                }
                ConversationContentPartV1::Attachment { .. } => {
                    let units = Self {
                        version: 1,
                        parts: vec![part.clone()],
                    }
                    .legacy_body()
                    .encode_utf16()
                    .count();
                    if used + units > 4_000 {
                        push_segment(&mut segments, &mut parts)?;
                        used = 0;
                    }
                    parts.push(part.clone());
                    used += units;
                }
            }
        }
        push_segment(&mut segments, &mut parts)?;
        if segments.is_empty() || segments.len() > 40 {
            return Err(invalid(
                "content",
                "exceeds the existing output segment budget",
            ));
        }
        Ok(segments)
    }
}

fn segment_part_id(original: &str, index: usize) -> Result<String, ContractValidationError> {
    let digest = crate::pdi_relay_canonical_sha256(&(
        "yichen.conversation.content.part.v1",
        original,
        index,
    ))?;
    Ok(format!("part-{}", &digest[..32]))
}
fn push_segment(
    segments: &mut Vec<ConversationContentV1>,
    parts: &mut Vec<ConversationContentPartV1>,
) -> Result<(), ContractValidationError> {
    if !parts.is_empty() {
        let mut content = ConversationContentV1 {
            version: 1,
            parts: std::mem::take(parts),
        };
        if content.legacy_body().trim().is_empty() {
            // A closing fence or code line may end exactly on the row limit.
            // Move its final visible character (or attachment) with the trailing
            // whitespace. Never acknowledge a body from which bytes disappeared.
            let previous = segments.last_mut()
                .ok_or_else(|| invalid("content", "cannot encode a whitespace-only row"))?;
            let mut suffix = Vec::new();
            while let Some(part) = previous.parts.pop() {
                match part {
                    ConversationContentPartV1::Text { part_id, mut text } => {
                        let Some((offset, _)) = text.char_indices().rfind(|(_, ch)| !ch.is_whitespace()) else {
                            suffix.push(ConversationContentPartV1::Text { part_id, text });
                            continue;
                        };
                        let tail = text.split_off(offset);
                        let tail_id = segment_part_id(&part_id, 1)?;
                        if !text.is_empty() {
                            previous.parts.push(ConversationContentPartV1::Text { part_id, text });
                        }
                        suffix.push(ConversationContentPartV1::Text { part_id: tail_id, text: tail });
                    }
                    attachment => suffix.push(attachment),
                }
                break;
            }
            previous.validate_message()?;
            suffix.reverse();
            suffix.append(&mut content.parts);
            content.parts = suffix;
        }
        content.validate_message()?;
        segments.push(content);
    }
    Ok(())
}

impl ServerConversationContentMessageV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.message.validate()?;
        self.content.validate_message()?;
        if self.message.body_text != self.content.legacy_body() {
            return Err(invalid(
                "body_text",
                "must retain the ordered legacy projection",
            ));
        }
        Ok(())
    }
}

impl ServerConversationContentMessageSendRequestV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.request.validate()?;
        self.content.validate_message()?;
        if self.request.body_text != self.content.legacy_body() {
            return Err(invalid(
                "body_text",
                "must retain the ordered legacy projection",
            ));
        }
        Ok(())
    }
}

impl PdiConversationContentOutputV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.content.validate()
    }
}

impl ConversationMediaUploadBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.scope.validate()?;
        lower_hex("conversation_id", &self.conversation_id, 32)?;
        self.media_ref.validate()?;
        match &self.publication {
            ConversationMediaPublicationV1::Human { mutation_id } => {
                lower_hex("mutation_id", mutation_id, 32)
            }
            ConversationMediaPublicationV1::AiReply {
                publication_id,
                delivery,
            } => {
                crate::validation::validate_identifier("publication_id", publication_id)?;
                delivery.validate()?;
                if delivery.scope != self.scope {
                    return Err(invalid(
                        "scope",
                        "must retain the original AI delivery scope",
                    ));
                }
                Ok(())
            }
            ConversationMediaPublicationV1::NativeReply { response_id } => {
                crate::validation::validate_identifier("response_id", response_id)
            }
            ConversationMediaPublicationV1::GuestReply {source_workspace_id,actor_id,publication_id} => {
                if !matches!(self.scope,PdiRelayScopeV1::Server {..}) {return Err(invalid("scope","guest replies require their registered Server scope"));}
                lower_hex("source_workspace_id",source_workspace_id,32)?;
                lower_hex("actor_id",actor_id,32)?;
                crate::validation::validate_identifier("publication_id",publication_id)
            }
        }
    }
}

impl ConversationMediaDownloadBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.scope.validate()?;
        lower_hex("conversation_id", &self.conversation_id, 32)?;
        lower_hex("message_id", &self.message_id, 32)?;
        self.media_ref.validate()
    }
}

impl ConversationMediaTransferBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Upload { binding } => binding.validate(),
            Self::Download { binding } => binding.validate(),
            Self::FrameworkDownload { binding } => binding.validate(),
            Self::FileUpload { binding } => binding.validate(),
            Self::FileDownload { binding } => binding.validate(),
        }
    }
    pub fn media_ref(&self) -> Option<&ConversationMediaRefV1> {
        match self {
            Self::Upload { binding } => Some(&binding.media_ref),
            Self::Download { binding } => Some(&binding.media_ref),
            Self::FrameworkDownload { binding } => Some(&binding.media_ref),
            Self::FileUpload { .. } | Self::FileDownload { .. } => None,
        }
    }
    pub fn file_ref(&self) -> Option<&crate::ConversationFileRefV1> {
        match self {
            Self::FileUpload { binding } => Some(&binding.file_ref),
            Self::FileDownload { binding } => Some(&binding.file_ref),
            _ => None,
        }
    }
    pub fn blob_ref(&self) -> ConversationTransferBlobRef<'_> {
        match self {
            Self::Upload { binding } => ConversationTransferBlobRef::Image(&binding.media_ref),
            Self::Download { binding } => ConversationTransferBlobRef::Image(&binding.media_ref),
            Self::FrameworkDownload { binding } => ConversationTransferBlobRef::Image(&binding.media_ref),
            Self::FileUpload { binding } => ConversationTransferBlobRef::File(&binding.file_ref),
            Self::FileDownload { binding } => ConversationTransferBlobRef::File(&binding.file_ref),
        }
    }
    pub fn is_upload(&self) -> bool {
        matches!(self, Self::Upload { .. } | Self::FileUpload { .. })
    }
    pub fn scope(&self) -> &PdiRelayScopeV1 {
        match self {
            Self::Upload { binding } => &binding.scope,
            Self::Download { binding } => &binding.scope,
            Self::FrameworkDownload { binding } => &binding.scope,
            Self::FileUpload { binding } => &binding.scope,
            Self::FileDownload { binding } => &binding.scope,
        }
    }
    pub fn conversation_id(&self) -> &str {
        match self {
            Self::Upload { binding } => &binding.conversation_id,
            Self::Download { binding } => &binding.conversation_id,
            Self::FrameworkDownload { binding } => &binding.conversation_id,
            Self::FileUpload { binding } => &binding.conversation_id,
            Self::FileDownload { binding } => &binding.conversation_id,
        }
    }
    pub fn object(&self) -> Result<crate::TransferObjectRef, ContractValidationError> {
        self.validate()?;
        Ok(crate::TransferObjectRef {
            domain: "conversation.media".into(),
            object_id: self.blob_ref().id().to_owned(),
            version: self.blob_ref().sha256().to_owned(),
            binding_generation: 1,
        })
    }
    pub fn validate_task(
        &self,
        descriptor: &crate::UnifiedTransferDescriptor,
        actor: &crate::TransferActor,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        descriptor.validate()?;
        actor.validate()?;
        let actor_scope_valid = match actor {
            crate::TransferActor::TrustedDevice { .. } => true,
            crate::TransferActor::ServerMember { .. } => {
                matches!(self.scope(), PdiRelayScopeV1::Server { .. })
            }
            crate::TransferActor::LocalCaller { .. } => {
                matches!(self,Self::Upload {binding} if matches!(binding.publication,ConversationMediaPublicationV1::NativeReply {..}))
            }
        };
        let (direction, object) = match self {
            Self::Upload { .. } | Self::FileUpload { .. } => (crate::TransferDirection::Upload, &descriptor.sink),
            Self::Download { .. } | Self::FrameworkDownload { .. } | Self::FileDownload { .. } => {
                (crate::TransferDirection::Download, &descriptor.source)
            }
        };
        if !actor_scope_valid
            || descriptor.direction != direction
            || *object != self.object()?
            || descriptor.source.domain != "conversation.media"
            || descriptor.sink.domain != "conversation.media"
            || descriptor.source.version != self.blob_ref().sha256()
            || descriptor.sink.version != self.blob_ref().sha256()
            || descriptor.total_bytes != self.blob_ref().byte_length()
            || descriptor.expected_sha256.as_deref() != Some(self.blob_ref().sha256())
        {
            return Err(invalid(
                "conversation_media_task",
                "must retain the exact media, direction and actor scope",
            ));
        }
        Ok(())
    }

    pub fn source_namespace(
        host: &crate::PdiHostSourceRefV1,
        source: &crate::PdiSoftwareSourceRefV1,
    ) -> Result<String, ContractValidationError> {
        host.validate()?;
        source.validate()?;
        if host.person_id != source.person_id {
            return Err(invalid(
                "conversation_media_source",
                "requires the original same-person source",
            ));
        }
        let digest = crate::pdi_relay_canonical_sha256(&(
            "yichen.transfer.personal.conversation.media.source.v1",
            host,
            source,
        ))?;
        Ok(format!("pdi-conversation-media-{digest}"))
    }

    pub fn source_namespace_for_binding(
        &self,
        host: &crate::PdiHostSourceRefV1,
        source: &crate::PdiSoftwareSourceRefV1,
    ) -> Result<String, ContractValidationError> {
        if matches!(self, Self::FrameworkDownload { .. }) {
            self.validate()?;
            host.validate()?;
            source.validate()?;
            if !matches!(self.scope(),PdiRelayScopeV1::Personal {workspace_id} if workspace_id==&host.source_workspace_id)
            {
                return Err(invalid(
                    "framework_media_source",
                    "requires the original Framework projection Host",
                ));
            }
            // Legacy Framework authentication proves a person/device, not a
            // PDI software workspace. Only those original principal fields
            // define this separate namespace; no client-supplied workspace
            // acquires PDI or conversation authority.
            let digest = crate::pdi_relay_canonical_sha256(&(
                "yichen.transfer.framework.conversation.media.source.v1",
                host,
                &source.person_id,
                &source.device_id,
            ))?;
            Ok(format!("framework-conversation-media-{digest}"))
        } else {
            Self::source_namespace(host, source)
        }
    }

    pub fn context_from_session(
        host: &crate::PdiHostSourceRefV1,
        source: &crate::PdiSoftwareSourceRefV1,
        session: &crate::RemoteAuthenticatedSession,
        now: u64,
    ) -> Result<crate::AuthenticatedTransferContext, ContractValidationError> {
        session.validate()?;
        let source_id = Self::source_namespace(host, source)?;
        let exact_capabilities = crate::validate_pdi_client_capabilities_for_version(
            crate::PDI_CLIENT_VERSION,
            &session.granted_capabilities,
        )
        .is_ok()
            || crate::validate_pdi_client_capabilities_for_version(
                crate::PDI_CLIENT_V3_VERSION,
                &session.granted_capabilities,
            )
            .is_ok();
        if session.kind != crate::RemoteAuthenticatedSessionKind::TrustedDevice
            || session.person_id != host.person_id
            || session.person_id != source.person_id
            || session.device_id != source.device_id
            || session.workspace_id != host.source_workspace_id
            || !exact_capabilities
            || !session
                .granted_capabilities
                .iter()
                .any(|value| value == "pdi.conversation.v1")
            || now == 0
            || now >= session.idle_expires_at_unix_ms
            || now >= session.expires_at_unix_ms
        {
            return Err(invalid(
                "conversation_media_session",
                "requires the current original authenticated conversation session",
            ));
        }
        let context = crate::AuthenticatedTransferContext {
            source_id,
            actor: crate::TransferActor::TrustedDevice {
                owner_id: session.person_id.clone(),
                device_id: session.device_id.clone(),
            },
            session_binding: session.session_id.clone(),
            connection_epoch: session.policy_generation,
        };
        context.validate()?;
        Ok(context)
    }
}

impl FrameworkConversationMediaDownloadBindingV1 {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.version)?;
        self.scope.validate()?;
        // The native host verifies the registered owner/session association.
        // Existing personal raw identifiers still resolve their original media.
        let length = if self.conversation_id.len() == 64 { 64 } else { 32 };
        lower_hex("conversation_id", &self.conversation_id, length)?;
        crate::validation::validate_identifier("message_id", &self.message_id)?;
        self.media_ref.validate()
    }
}

fn version(value: u16) -> Result<(), ContractValidationError> {
    if value == CONVERSATION_CONTENT_VERSION {
        Ok(())
    } else {
        Err(invalid(
            "version",
            "unsupported conversation content version",
        ))
    }
}
fn lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err(invalid(
            field,
            "requires the exact lowercase hexadecimal identifier",
        ))
    }
}
fn visible(field: &'static str, value: &str, max: usize) -> Result<(), ContractValidationError> {
    if !value.trim().is_empty()
        && value.chars().count() <= max
        && !value.chars().any(char::is_control)
    {
        Ok(())
    } else {
        Err(invalid(field, "requires bounded visible static text"))
    }
}
fn invalid(field: &'static str, detail: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn content() -> ConversationContentV1 {
        ConversationContentV1 {
            version: 1,
            parts: vec![
                ConversationContentPartV1::Text {
                    part_id: "before".into(),
                    text: "before".into(),
                },
                ConversationContentPartV1::Attachment {
                    part_id: "image".into(),
                    attachment: ConversationContentAttachmentV1 {
                        media_ref: ConversationMediaRefV1 {
                            version: 1,
                            media_id: "a".repeat(32),
                            sha256: "b".repeat(64),
                            byte_length: 123,
                            mime_type: "image/gif".into(),
                            width: 120,
                            height: 100,
                            animated: true,
                        },
                        display_name: "happy.gif".into(),
                        metadata: ConversationAttachmentMetadataV1 {
                            sticker: None,
                            meme: Some(ConversationMemeMetadataV1 {
                                id: "m_1".into(),
                                category: "happy".into(),
                                tags: vec!["gentle".into()],
                                variant: ConversationMemeVariantV1::Small,
                            }),
                        },
                    },
                },
                ConversationContentPartV1::Text {
                    part_id: "after".into(),
                    text: "after".into(),
                },
            ],
        }
    }
    #[test]
    fn ordered_content_and_pure_image_have_readable_legacy_projection() {
        let mut value = content();
        value.validate().unwrap();
        assert_eq!(
            value.legacy_body(),
            "before[\u{8868}\u{60c5}\u{5305}\u{ff1a}happy\u{ff1b}m_1]after"
        );
        value.parts = vec![value.parts[1].clone()];
        value.validate().unwrap();
        assert!(!value.legacy_body().is_empty());
    }
    #[test]
    fn fingerprint_binds_order_image_identity_and_static_metadata() {
        let original = content();
        let digest = original.fingerprint().unwrap();
        let mut changed = original.clone();
        changed.parts.swap(0, 2);
        assert_ne!(changed.fingerprint().unwrap(), digest);
        let mut changed = original;
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut changed.parts[1] else {
            panic!()
        };
        attachment.media_ref.sha256 = "c".repeat(64);
        assert_ne!(changed.fingerprint().unwrap(), digest);
    }
    #[test]
    fn strict_shapes_and_budgets_do_not_accept_paths_or_oversized_small_variants() {
        let original = content();
        let mut wire = serde_json::to_value(&original).unwrap();
        wire["parts"][1]["attachment"]["media_ref"]["local_path"] =
            serde_json::json!("C:/private/image.gif");
        assert!(serde_json::from_value::<ConversationContentV1>(wire).is_err());
        let mut changed = original;
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut changed.parts[1] else {
            panic!()
        };
        attachment.media_ref.width = 321;
        assert!(changed.validate().is_err());
    }
    #[test]
    fn unicode_mixed_content_matches_the_cross_language_golden() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/conversation-content-v1.json"
        ))
        .unwrap();
        let content: ConversationContentV1 =
            serde_json::from_value(fixture["content"].clone()).unwrap();
        assert_eq!(
            content.fingerprint().unwrap(),
            fixture["content_sha256"].as_str().unwrap()
        );
    }
    #[test]
    fn long_ai_publications_segment_atomically_without_losing_image_order() {
        let mut value = content();
        let ConversationContentPartV1::Text { text, .. } = &mut value.parts[0] else {
            panic!()
        };
        *text = "\u{1f600}".repeat(2_001);
        let ConversationContentPartV1::Text { text, .. } = &mut value.parts[2] else {
            panic!()
        };
        *text = "end".repeat(2_001);
        assert!(value.validate_message().is_err());
        let segments = value.message_segments().unwrap();
        assert!(segments.len() > 1);
        for segment in &segments {
            segment.validate_message().unwrap();
        }
        assert_eq!(
            segments
                .iter()
                .map(ConversationContentV1::legacy_body)
                .collect::<String>(),
            value.legacy_body()
        );
        assert_eq!(
            segments
                .iter()
                .flat_map(|segment| &segment.parts)
                .filter(|part| matches!(part, ConversationContentPartV1::Attachment { .. }))
                .count(),
            1
        );
    }
    #[test]
    fn segment_boundary_preserves_the_end_of_a_code_block_and_final_newline() {
        let text = format!("{}{}\r\n  ", "x".repeat(3995), "\u{1f600}\u{60}\u{60}\u{60}");
        let body = ConversationContentV1::from_legacy_text("id", &text);
        let rows = body.message_segments().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().map(ConversationContentV1::legacy_body).collect::<String>(), text);
        assert!(rows.iter().all(|row| row.validate_message().is_ok()));
        let unrepresentable = format!("{}z", " ".repeat(4000));
        assert!(ConversationContentV1::from_legacy_text("id", &unrepresentable).message_segments().is_err());
    }

    #[test]
    fn framework_namespace_does_not_grant_pdi_workspace_authority() {
        let host = crate::PdiHostSourceRefV1 {
            person_id: "a".repeat(64),
            device_id: "b".repeat(32),
            source_workspace_id: "host-workspace".into(),
        };
        let mut peer = crate::PdiSoftwareSourceRefV1 {
            person_id: "c".repeat(64),
            device_id: "d".repeat(32),
            source_workspace_id: "unproved-workspace".into(),
            software_id: "beichen".into(),
        };
        let ConversationContentPartV1::Attachment { attachment, .. } = content().parts.remove(1)
        else {
            panic!()
        };
        let framework = ConversationMediaTransferBindingV1::FrameworkDownload {
            binding: FrameworkConversationMediaDownloadBindingV1 {
                version: 1,
                scope: PdiRelayScopeV1::Personal {
                    workspace_id: host.source_workspace_id.clone(),
                },
                conversation_id: "e".repeat(64),
                message_id: "message-1".into(),
                media_ref: attachment.media_ref,
            },
        };
        let namespace = framework
            .source_namespace_for_binding(&host, &peer)
            .unwrap();
        peer.source_workspace_id = "another-unproved-workspace".into();
        assert_eq!(
            framework
                .source_namespace_for_binding(&host, &peer)
                .unwrap(),
            namespace
        );
        assert!(ConversationMediaTransferBindingV1::source_namespace(&host, &peer).is_err());
        peer.device_id = "f".repeat(32);
        assert_ne!(
            framework
                .source_namespace_for_binding(&host, &peer)
                .unwrap(),
            namespace
        );
    }
    #[test]
    fn static_meme_metadata_uses_the_shared_sixty_four_tag_budget() {
        let mut value = content();
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut value.parts[1] else {
            panic!()
        };
        attachment.metadata.meme.as_mut().unwrap().tags =
            (0..64).map(|index| format!("tag-{index}")).collect();
        value.validate().unwrap();
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut value.parts[1] else {
            panic!()
        };
        attachment
            .metadata
            .meme
            .as_mut()
            .unwrap()
            .tags
            .push("tag-64".into());
        assert!(value.validate().is_err());
    }
    #[test]
    fn human_sticker_tags_are_static_small_metadata_not_ai_meme_fields() {
        let mut value = content();
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut value.parts[1] else {
            panic!()
        };
        attachment.metadata = ConversationAttachmentMetadataV1 {
            meme: None,
            sticker: Some(ConversationStickerMetadataV1 {
                id: "sticker-generated-id".into(),
                tags: vec!["\u{8d5e}\u{540c}".into(), "hello".into()],
            }),
        };
        value.parts = vec![value.parts[1].clone()];
        value.validate_message().unwrap();
        assert_eq!(
            value.legacy_body(),
            "[\u{8868}\u{60c5}\u{5305}\u{ff1a}\u{8d5e}\u{540c}\u{ff1b}hello]"
        );
        let wire = serde_json::to_value(&value).unwrap();
        assert!(
            wire["parts"][0]["attachment"]["metadata"]
                .get("meme")
                .is_none()
        );
        let mut changed = value.clone();
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut changed.parts[0] else {
            panic!()
        };
        attachment
            .metadata
            .sticker
            .as_mut()
            .unwrap()
            .tags
            .push("hello".into());
        assert!(changed.validate().is_err());
        let ConversationContentPartV1::Attachment { attachment, .. } = &mut value.parts[0] else {
            panic!()
        };
        attachment.media_ref.width = 321;
        assert!(value.validate().is_err());
    }

    #[test]
    fn file_bindings_use_explicit_references_and_keep_the_image_wire_shape() {
        let file = crate::ConversationFileRefV1 {
            version: 1, file_id: "a".repeat(32), sha256: "b".repeat(64),
            byte_length: 42, mime_type: "application/octet-stream".into(),
        };
        let binding = ConversationMediaTransferBindingV1::FileUpload {
            binding: crate::ConversationFileUploadBindingV1 {
                version: 1,
                scope: PdiRelayScopeV1::Personal { workspace_id: "source-workspace".into() },
                conversation_id: "c".repeat(32),
                publication: ConversationMediaPublicationV1::Human { mutation_id: "d".repeat(32) },
                file_ref: file.clone(),
            },
        };
        assert!(binding.media_ref().is_none());
        assert_eq!(binding.file_ref(), Some(&file));
        let wire = serde_json::to_value(&binding).unwrap();
        assert_eq!(wire["direction"], "file_upload");
        assert!(wire["binding"].get("media_ref").is_none());
        let object = binding.object().unwrap();
        let actor = crate::TransferActor::TrustedDevice { owner_id: "owner".into(), device_id: "device".into() };
        let mut descriptor = crate::UnifiedTransferDescriptor {
            identity: crate::UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
                transfer_id: "original-task".into(), idempotency_key: "original-operation".into() },
            direction: crate::TransferDirection::Upload, source: object.clone(), sink: object,
            total_bytes: 42, chunk_bytes: 64, checksum_algorithm: crate::TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(file.sha256.clone()),
        };
        binding.validate_task(&descriptor, &actor).unwrap();
        assert!(binding.validate_task(&descriptor, &crate::TransferActor::LocalCaller {
            caller_id: "owner".into(), device_id: "device".into(),
        }).is_err());
        assert!(binding.validate_task(&descriptor, &crate::TransferActor::ServerMember {
            member_id: "member".into(), device_id: "device".into(),
        }).is_err());
        descriptor.total_bytes += 1;
        assert!(binding.validate_task(&descriptor, &actor).is_err());

        let ConversationContentPartV1::Attachment { attachment, .. } = content().parts.remove(1) else { unreachable!() };
        let image_upload = ConversationMediaUploadBindingV1 {
            version: 1,
            scope: PdiRelayScopeV1::Personal { workspace_id: "source-workspace".into() },
            conversation_id: "c".repeat(32),
            publication: ConversationMediaPublicationV1::Human { mutation_id: "d".repeat(32) },
            media_ref: attachment.media_ref,
        };
        assert_eq!(
            serde_json::to_value(ConversationMediaTransferBindingV1::Upload { binding: image_upload.clone() }).unwrap(),
            serde_json::json!({"direction": "upload", "binding": image_upload}),
        );
    }
}
