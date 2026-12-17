//! Isolated acceptance evidence from existing Server business results, not requests.
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    CONVERSATION_CONTENT_MESSAGES_ACTION, CONVERSATION_CONTENT_RECEIPT_ACTION,
    CONVERSATION_CONTENT_SEND_ACTION, CONVERSATION_FILE_MAX_BYTES,
    CONVERSATION_FILE_MAX_REFERENCES, CONVERSATION_FILE_RECEIPT_ACTION,
    CONVERSATION_FILE_SEND_ACTION, CONVERSATION_MEDIA_MAX_BYTES, CONVERSATION_MEDIA_MAX_PARTS,
    ConversationContentPartV1, ConversationMediaPublicationV1, ConversationMediaTransferBindingV1,
    ConversationTransferBlobRef, PdiRelayScopeV1, RemoteRequestEffect,
    SERVER_CONVERSATION_MAX_MESSAGE_PAGE_SIZE, ServerConversationContentMessageReceiptV1,
    ServerConversationContentMessageSendResultV1, ServerConversationContentMessageV1,
    ServerConversationFileMessageReceiptV1, ServerConversationFileMessageSendResultV1,
    ServerConversationMessage, ServerConversationMessageReceipt,
    ServerConversationMessageSendResult, TransferCommitReceipt, TransferCommitStatus,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::remote_capability_adapter::{
    CONVERSATION_MESSAGE_RECEIPT_ACTION, CONVERSATION_MESSAGE_SEND_ACTION,
    SERVER_CONVERSATION_CONTENT_ID,
};

pub(super) const STAGE: &str = "conversation.wire_evidence";
const MAX_HISTORY_ROWS: usize = 8;

pub(crate) fn verified_conversation_test_scope(
    identifier: &str,
    startup: &yichen_maintenance::activation::StartupContext,
    layout: &DataRootLayout,
) -> bool {
    use crate::startup_diagnostics::safe_existing_ancestors;

    // The launcher binds the WebView identifier to the exact installation.
    // That identifier alone says nothing about the Data root or release channel.
    startup.use_explicit_data_root
        && candidate_layout_matches(identifier, &startup.installation_root, layout.data_root())
        && layout.program_root() == startup.resource_root
        && safe_existing_ancestors(&startup.data_root)
        && std::env::var_os("YICHEN_DATA_ROOT")
            .and_then(|root| Path::new(&root).canonicalize().ok())
            .is_some_and(|path| path == layout.data_root())
        && safe_existing_ancestors(&layout.directory(DataDirectory::Logs))
        && yichen_maintenance::manifest::PortableRelease::read(&startup.resource_root).is_ok_and(
            |release| {
                release.schema_version == 2
                    && release
                        .build_id
                        .as_deref()
                        .is_some_and(|id| lower_hex(id, 64))
                    && release.distribution == "portable-release"
                    && release.release_channel.as_deref() == Some("internal")
                    && release.package_profile.as_deref() == Some("internal")
                    && !release.temporary_auth_bypass_capable
            },
        )
}

fn candidate_layout_matches(identifier: &str, install: &Path, data: &Path) -> bool {
    let Some(install_name) = install.to_str().filter(|_| install.is_absolute()) else {
        return false;
    };
    let install_name = install_name.strip_prefix(r"\\?\").unwrap_or(install_name);
    let digest = format!("{:x}", Sha256::digest(install_name.to_lowercase()));
    let exact_launch = identifier.strip_prefix(crate::LOCAL_TEST_INSTANCE_IDENTIFIER_PREFIX)
        == Some(&digest[..16]);
    // The exact Setup QA layout has a separate sibling for Data, not the normal install/data.
    exact_launch
        && data
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("data"))
        && data.parent().is_some_and(|parent| {
            parent != install
                && parent.parent().is_some_and(|base| Some(base) == install.parent())
                && parent.file_name().and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("qa-"))
        })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Evidence {
    Published {
        mutation_id: String,
        via_original_receipt: bool,
        thread_digest: String,
        message: Message,
    },
    History {
        thread_digest: String,
        page_message_count: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_before_thread_sequence: Option<u64>,
        messages: Vec<Message>,
    },
    ReceiverConfirmed {
        thread_digest: String,
        business_message_id: String,
        receipt_digest: String,
        attachment: Part,
    },
    UploadConfirmed {
        thread_digest: String,
        mutation_id: String,
        receipt_digest: String,
        attachment: Part,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Message {
    business_message_id: String,
    thread_sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to_message_id: Option<String>,
    ordered_parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    framework_segment: Option<FrameworkSegment>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Part {
    Text,
    Image { sha256: String, byte_length: u64 },
    File { sha256: String, byte_length: u64 },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrameworkSegment {
    response_digest: String,
    ordinal: u64,
    count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<DeliveryStatus>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DeliveryStatus {
    Delivered,
    Failed,
    PublicationUncertain,
}

fn lower_hex(value: &str, len: usize) -> bool {
    super::safe_hex(value, len) && !value.bytes().any(|byte| byte.is_ascii_uppercase())
}

fn digest(domain: &str, value: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update([0]);
    hash.update(value);
    format!("{:x}", hash.finalize())
}

impl Part {
    fn attachment(reference: ConversationTransferBlobRef<'_>) -> Option<Self> {
        reference.validate().ok()?;
        let sha256 = reference.sha256().to_owned();
        let byte_length = reference.byte_length();
        Some(match reference {
            ConversationTransferBlobRef::Image(_) => Self::Image {
                sha256,
                byte_length,
            },
            ConversationTransferBlobRef::File(_) => Self::File {
                sha256,
                byte_length,
            },
        })
    }

    fn valid(&self) -> bool {
        match self {
            Self::Text => true,
            Self::Image {
                sha256,
                byte_length,
            } => lower_hex(sha256, 64) && (1..=CONVERSATION_MEDIA_MAX_BYTES).contains(byte_length),
            Self::File {
                sha256,
                byte_length,
            } => lower_hex(sha256, 64) && *byte_length <= CONVERSATION_FILE_MAX_BYTES,
        }
    }
}

impl Message {
    fn new(row: &ServerConversationMessage, ordered_parts: Vec<Part>) -> Self {
        Self {
            business_message_id: row.message_id.clone(),
            thread_sequence: row.thread_sequence,
            reply_to_message_id: row.reply_to_message_id.clone(),
            ordered_parts,
            framework_segment: None,
        }
    }

    fn structured(row: &ServerConversationContentMessageV1) -> Option<Self> {
        row.validate().ok()?;
        let parts = row
            .content
            .parts
            .iter()
            .map(|part| match part {
                ConversationContentPartV1::Text { .. } => Some(Part::Text),
                ConversationContentPartV1::Attachment { attachment, .. } => {
                    Part::attachment(ConversationTransferBlobRef::Image(&attachment.media_ref))
                }
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self::new(&row.message, parts))
    }

    fn valid(&self) -> bool {
        lower_hex(&self.business_message_id, 32)
            && self.thread_sequence > 0
            && self
                .reply_to_message_id
                .as_deref()
                .is_none_or(|id| lower_hex(id, 32))
            && (1..=CONVERSATION_MEDIA_MAX_PARTS).contains(&self.ordered_parts.len())
            && self.ordered_parts.iter().all(Part::valid)
            && self.framework_segment.as_ref().is_none_or(|segment| {
                lower_hex(&segment.response_digest, 64) && segment.ordinal < segment.count
            })
    }
}

impl Evidence {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Published {
                mutation_id,
                thread_digest,
                message,
                ..
            } => lower_hex(mutation_id, 32) && lower_hex(thread_digest, 64) && message.valid(),
            Self::History {
                thread_digest,
                page_message_count,
                next_before_thread_sequence,
                messages,
            } => {
                lower_hex(thread_digest, 64)
                    && next_before_thread_sequence.is_none_or(|sequence| sequence > 0)
                    && *page_message_count <= SERVER_CONVERSATION_MAX_MESSAGE_PAGE_SIZE as usize
                    && messages.len() == (*page_message_count).min(MAX_HISTORY_ROWS)
                    && !messages.is_empty()
                    && messages.iter().all(Message::valid)
                    && messages
                        .windows(2)
                        .all(|rows| rows[0].thread_sequence < rows[1].thread_sequence)
            }
            Self::ReceiverConfirmed {
                thread_digest,
                business_message_id,
                receipt_digest,
                attachment,
            } => {
                lower_hex(thread_digest, 64)
                    && lower_hex(business_message_id, 32)
                    && lower_hex(receipt_digest, 64)
                    && !matches!(attachment, Part::Text)
                    && attachment.valid()
            }
            Self::UploadConfirmed {
                thread_digest,
                mutation_id,
                receipt_digest,
                attachment,
            } => {
                lower_hex(thread_digest, 64)
                    && lower_hex(mutation_id, 32)
                    && lower_hex(receipt_digest, 64)
                    && !matches!(attachment, Part::Text)
                    && attachment.valid()
            }
        }
    }
}

fn thread_digest(thread: &str) -> String {
    digest("yichen.connection-debug.server-thread.v1", thread)
}

fn segmentation(data: &Value, row: &ServerConversationMessage) -> Option<FrameworkSegment> {
    if row.author_role_id != "framework" {
        return None;
    }
    let part = data.get("message_parts")?.get(&row.message_id)?;
    let response = part.get("response_id")?.as_str()?;
    let ordinal = part.get("response_ordinal")?.as_u64()?;
    let count = part.get("response_segment_count")?.as_u64()?;
    let status = match part.get("response_delivery_status") {
        None => None,
        Some(value) => Some(match value.as_str()? {
            "delivered" => DeliveryStatus::Delivered,
            "failed" => DeliveryStatus::Failed,
            "publication_uncertain" => DeliveryStatus::PublicationUncertain,
            _ => return None,
        }),
    };
    if response.is_empty() || response.len() > 256 || ordinal >= count {
        return None;
    }
    Some(FrameworkSegment {
        response_digest: digest("yichen.connection-debug.server-response.v1", response),
        ordinal,
        count,
        status,
    })
}

fn history(request: &WorkspaceRemoteCapabilityInvokeRequest, data: &Value) -> Option<Evidence> {
    let page = data.get("content_message_page")?;
    let thread = page.get("thread_id")?.as_str()?;
    let rows = page.get("messages")?.as_array()?;
    if page.get("version")?.as_u64()? != 1
        || request.arguments.get("thread_id")?.as_str()? != thread
        || !lower_hex(thread, 32)
        || rows.is_empty()
        || rows.len() > SERVER_CONVERSATION_MAX_MESSAGE_PAGE_SIZE as usize
    {
        return None;
    }
    let messages = rows[rows.len().saturating_sub(MAX_HISTORY_ROWS)..]
        .iter()
        .map(|row| {
            let row = ServerConversationContentMessageV1::deserialize(row).ok()?;
            if row.message.thread_id != thread {
                return None;
            }
            let mut message = Message::structured(&row)?;
            message.framework_segment = segmentation(data, &row.message);
            Some(message)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Evidence::History {
        thread_digest: thread_digest(thread),
        page_message_count: rows.len(),
        next_before_thread_sequence: page
            .get("next_before_thread_sequence")
            .and_then(Value::as_u64),
        messages,
    })
}

fn published(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    data: &Value,
    recovered: bool,
) -> Option<Evidence> {
    let mutation_id = request.arguments.get("mutation_id")?.as_str()?;
    if !lower_hex(mutation_id, 32) {
        return None;
    }
    let lookup = request.effect == RemoteRequestEffect::ReadOnly;
    let payload = if lookup {
        let receipt = data.get("receipt")?;
        if receipt.get("mutation_id")?.as_str()? != mutation_id
            || receipt.get("request_fingerprint")?.as_str()?
                != request.arguments.get("request_fingerprint")?.as_str()?
        {
            return None;
        }
        receipt
    } else {
        if request.idempotency_key.as_deref() != Some(mutation_id) {
            return None;
        }
        data
    };
    let (thread, message) = match (request.action.as_str(), lookup) {
        (CONVERSATION_MESSAGE_SEND_ACTION, false) => {
            let result =
                ServerConversationMessageSendResult::deserialize(payload.get("result")?).ok()?;
            if result.message.body_text != request.arguments.get("body_text")?.as_str()?
                || result.message.reply_to_message_id.as_deref()
                    != request
                        .arguments
                        .get("reply_to_message_id")
                        .and_then(Value::as_str)
            {
                return None;
            }
            legacy_message(result)?
        }
        (CONVERSATION_MESSAGE_RECEIPT_ACTION, true) => {
            let receipt = ServerConversationMessageReceipt::deserialize(payload).ok()?;
            legacy_message(receipt.result?)?
        }
        (CONVERSATION_CONTENT_SEND_ACTION, false) => structured_message(
            ServerConversationContentMessageSendResultV1::deserialize(payload.get("result")?)
                .ok()?,
        )?,
        (CONVERSATION_CONTENT_RECEIPT_ACTION, true) => {
            let receipt = ServerConversationContentMessageReceiptV1::deserialize(payload).ok()?;
            if receipt.version != 1 {
                return None;
            }
            structured_message(receipt.result?)?
        }
        (CONVERSATION_FILE_SEND_ACTION, false) => file_message(
            ServerConversationFileMessageSendResultV1::deserialize(payload.get("result")?).ok()?,
        )?,
        (CONVERSATION_FILE_RECEIPT_ACTION, true) => {
            let receipt = ServerConversationFileMessageReceiptV1::deserialize(payload).ok()?;
            if receipt.version != 1 {
                return None;
            }
            file_message(receipt.result?)?
        }
        _ => return None,
    };
    Some(Evidence::Published {
        mutation_id: mutation_id.to_owned(),
        via_original_receipt: lookup || recovered,
        thread_digest: thread_digest(&thread),
        message,
    })
}

fn legacy_message(result: ServerConversationMessageSendResult) -> Option<(String, Message)> {
    result.validate().ok()?;
    Some((
        result.thread.thread_id,
        Message::new(&result.message, vec![Part::Text]),
    ))
}

fn structured_message(
    result: ServerConversationContentMessageSendResultV1,
) -> Option<(String, Message)> {
    if result.version != 1
        || result.thread.thread_id != result.message.message.thread_id
        || result.thread.latest_thread_sequence != result.message.message.thread_sequence
    {
        return None;
    }
    Some((
        result.thread.thread_id,
        Message::structured(&result.message)?,
    ))
}

fn file_message(result: ServerConversationFileMessageSendResultV1) -> Option<(String, Message)> {
    if result.version != 1
        || result.thread.thread_id != result.message.thread_id
        || result.thread.latest_thread_sequence != result.message.thread_sequence
        || !(1..=CONVERSATION_FILE_MAX_REFERENCES).contains(&result.files.len())
    {
        return None;
    }
    result.message.validate().ok()?;
    let parts = result
        .files
        .iter()
        .map(|file| Part::attachment(ConversationTransferBlobRef::File(&file.file_ref)))
        .collect::<Option<Vec<_>>>()?;
    Some((
        result.thread.thread_id,
        Message::new(&result.message, parts),
    ))
}

fn capability_evidence(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    result: &WorkspaceRemoteCapabilityInvokeResult,
    recovered: bool,
) -> Option<Evidence> {
    if request.content_id != SERVER_CONVERSATION_CONTENT_ID
        || result.content_id != request.content_id
        || result.action != request.action
    {
        return None;
    }
    match request.action.as_str() {
        CONVERSATION_CONTENT_MESSAGES_ACTION if request.effect == RemoteRequestEffect::ReadOnly => {
            history(request, &result.data)
        }
        _ => published(request, &result.data, recovered),
    }
    .filter(Evidence::valid)
}

pub(crate) fn record_server_conversation_result(
    host: bool,
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    result: &WorkspaceRemoteCapabilityInvokeResult,
    via_original_receipt: bool,
    trace_id: &str,
) {
    if super::CONVERSATION_EVIDENCE_ENABLED.get().is_none() {
        return;
    }
    if let Some(evidence) = capability_evidence(request, result, via_original_receipt) {
        record(
            evidence,
            &request.workspace_id,
            if host { "server_host" } else { "client" },
            Some(trace_id),
        );
    }
}

fn receiver_confirmation(
    binding: &ConversationMediaTransferBindingV1,
    receipt: &TransferCommitReceipt,
) -> Option<Evidence> {
    let message_id = match binding {
        ConversationMediaTransferBindingV1::Download { binding } => &binding.message_id,
        ConversationMediaTransferBindingV1::FileDownload { binding } => &binding.message_id,
        _ => return None,
    };
    let (receipt_digest, attachment) = received_attachment(binding, receipt)?;
    let evidence = Evidence::ReceiverConfirmed {
        thread_digest: thread_digest(binding.conversation_id()),
        business_message_id: message_id.clone(),
        receipt_digest,
        attachment,
    };
    evidence.valid().then_some(evidence)
}

pub(crate) fn record_server_receiver_confirmation(
    binding: &ConversationMediaTransferBindingV1,
    receipt: &TransferCommitReceipt,
) {
    if super::CONVERSATION_EVIDENCE_ENABLED.get().is_none() {
        return;
    }
    let PdiRelayScopeV1::Server { workspace_id, .. } = binding.scope() else {
        return;
    };
    if let Some(evidence) = receiver_confirmation(binding, receipt) {
        record(evidence, workspace_id, "client", None);
    }
}

pub(crate) fn record_server_upload_confirmation(
    binding: &ConversationMediaTransferBindingV1,
    receipt: &TransferCommitReceipt,
) {
    if super::CONVERSATION_EVIDENCE_ENABLED.get().is_none() {
        return;
    }
    let PdiRelayScopeV1::Server { workspace_id, .. } = binding.scope() else {
        return;
    };
    let publication = match binding {
        ConversationMediaTransferBindingV1::Upload { binding } => &binding.publication,
        ConversationMediaTransferBindingV1::FileUpload { binding } => &binding.publication,
        _ => return,
    };
    let ConversationMediaPublicationV1::Human { mutation_id } = publication else {
        return;
    };
    if let Some((receipt_digest, attachment)) = received_attachment(binding, receipt) {
        let evidence = Evidence::UploadConfirmed {
            thread_digest: thread_digest(binding.conversation_id()),
            mutation_id: mutation_id.clone(),
            receipt_digest,
            attachment,
        };
        if evidence.valid() {
            record(evidence, workspace_id, "client", None);
        }
    }
}

fn received_attachment(
    binding: &ConversationMediaTransferBindingV1,
    receipt: &TransferCommitReceipt,
) -> Option<(String, Part)> {
    let reference = binding.blob_ref();
    if receipt.status != TransferCommitStatus::Committed
        || receipt.size_bytes != reference.byte_length()
        || receipt.sha256 != reference.sha256()
    {
        return None;
    }
    receipt.validate().ok()?;
    Some((
        digest(
            "yichen.connection-debug.receiver-receipt.v1",
            &receipt.receipt_id,
        ),
        Part::attachment(reference)?,
    ))
}

fn record(evidence: Evidence, workspace_id: &str, direction: &'static str, trace_id: Option<&str>) {
    super::record_if_enabled(|| {
        let mut record =
            super::diagnostic_record(STAGE, None, 0, None, None, None, Some(direction));
        record.conversation_evidence = Some(evidence);
        record.trace_id = trace_id
            .filter(|value| super::safe_hex(value, 32))
            .map(str::to_owned);
        record.source_digest = Some(yichen_contracts::mobile_server_member_diagnostic_digest(
            yichen_contracts::MobileDiagnosticDigestKind::Source,
            workspace_id,
        ));
        record
    });
}

#[cfg(test)]
#[path = "interconnect_debug_conversation_tests.rs"]
mod tests;
