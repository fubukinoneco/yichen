use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    AuthenticatedTransferContext, ContractValidationError, ErrorEnvelope, RemoteRegistrationSecret,
    TRANSFER_CHUNK_BYTES, TransferActor, TransferCommitReceipt, TransferDirection,
    TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    VerifiedTransferChunk, validate_transfer_sha256,
};

pub const TRANSFER_MANAGEMENT_OPERATION: &str = "transfer.manage";
pub const TRANSFER_RECEIVED_STREAM_SIGNATURE_DOMAIN: &str = "yichen.transfer.received.stream.v1";
pub const TRANSFER_DOWNLOAD_RECEIPT_SIGNATURE_DOMAIN: &str = "yichen.transfer.download.receipt.v1";
pub const TRANSFER_VERIFIED_RANGES_PAGE_MAX: u32 = 256;
pub const COMPONENT_USER_DATA_TRANSFER_DOMAIN: &str = "component.user_data";
pub const COMPONENT_USER_DATA_TRANSFER_MAX_BYTES: u64 = 240 * 1024;
// 4,096 entries, 128 code points at six escaped JSON bytes, plus fixed fields.
pub const COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES: u64 = 14 + 4_096 * (128 * 6 + 80);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentUserDataDownloadOperation {
    Read,
    List,
}

impl ComponentUserDataDownloadOperation {
    pub const fn max_bytes(self) -> u64 {
        match self {
            Self::Read => COMPONENT_USER_DATA_TRANSFER_MAX_BYTES,
            Self::List => COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES,
        }
    }
}

/// Opaque references only. Selection and native destination authority are
/// established outside this wire shape by the owning domain/composition root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferResourceRequest {
    ConversationMediaUpload {
        binding: crate::ConversationMediaUploadBindingV1,
        source: TransferObjectRef,
    },
    ConversationMediaDownload {
        binding: crate::ConversationMediaDownloadBindingV1,
        receiver: TransferReceiverIntent,
    },
    FrameworkConversationMediaDownload {
        binding:crate::FrameworkConversationMediaDownloadBindingV1,
        receiver:TransferReceiverIntent,
    },
    ConversationFileUpload {
        binding: crate::ConversationFileUploadBindingV1,
        source: TransferObjectRef,
    },
    ConversationFileDownload {
        binding: crate::ConversationFileDownloadBindingV1,
        receiver: TransferReceiverIntent,
    },
    FileDownload {
        entry_ref: String,
        expected_revision: String,
        receiver: TransferReceiverIntent,
    },
    FileUpload {
        parent_ref: String,
        name: String,
        overwrite: Option<TransferFileOverwrite>,
        source: TransferObjectRef,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        total_bytes: u64,
    },
    ComponentAssetUpload {
        component_id: String,
        instance_id: String,
        client_session_id: String,
        asset_id: String,
        display_name: String,
        source: TransferObjectRef,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        total_bytes: u64,
    },
    ComponentUserDataDownload {
        component_id: String,
        instance_id: String,
        client_session_id: String,
        relative_path: String,
        operation: ComponentUserDataDownloadOperation,
        receiver: TransferReceiverIntent,
    },
    ComponentUserDataAtomicReplaceUpload {
        component_id: String,
        instance_id: String,
        client_session_id: String,
        relative_path: String,
        source: TransferObjectRef,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        total_bytes: u64,
        sha256: String,
    },
    AppearanceDownload {
        member_id: String,
        version: String,
        asset_id: String,
        receiver: TransferReceiverIntent,
    },
    AppearanceUpload {
        version: String,
        asset_id: String,
        source: TransferObjectRef,
    },
    PersonalAppearanceDownload {
        source_ref: crate::PdiSoftwareSourceRefV1,
        content_version: String,
        asset_id: String,
        receiver: TransferReceiverIntent,
    },
    PersonalAppearanceUpload {
        source_ref: crate::PdiSoftwareSourceRefV1,
        content_version: String,
        asset_id: String,
        source: TransferObjectRef,
    },
}

/// The original appearance content projection without a fictitious Server
/// member owner. Source authority is carried separately in the task binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PersonalAppearanceTransferAsset {
    pub asset_id: String,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub mime_type: String,
}

/// Immutable recovery facts in the original journal, never authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PersonalAppearanceTransferBinding {
    pub host_source_ref: crate::PdiHostSourceRefV1,
    pub source_ref: crate::PdiSoftwareSourceRefV1,
    pub content_version: String,
    pub asset: PersonalAppearanceTransferAsset,
}

impl PersonalAppearanceTransferAsset {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.asset_id.len() != 32 || !self.asset_id.bytes().all(|byte|
            byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || self.mime_type != "image/png" || self.byte_length == 0 || self.byte_length > 1_400_000 {
            return Err(invalid("personal_appearance_asset"));
        }
        validate_transfer_sha256(&self.sha256)
    }
}

impl PersonalAppearanceTransferBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.host_source_ref.validate()?;
        self.source_ref.validate()?;
        self.asset.validate()?;
        validate_transfer_sha256(&self.content_version)?;
        if self.host_source_ref.person_id != self.source_ref.person_id {
            return Err(invalid("personal_appearance_source"));
        }
        Ok(())
    }

    pub fn source_id(&self) -> Result<String, ContractValidationError> {
        self.validate()?;
        Self::source_namespace(&self.host_source_ref, &self.source_ref)
    }

    pub fn source_namespace(host_source_ref: &crate::PdiHostSourceRefV1,
        source_ref: &crate::PdiSoftwareSourceRefV1) -> Result<String, ContractValidationError> {
        host_source_ref.validate()?;
        source_ref.validate()?;
        if host_source_ref.person_id != source_ref.person_id {
            return Err(invalid("personal_appearance_source"));
        }
        let encoded = serde_json::to_vec(&(
            "yichen.transfer.personal.appearance.source.v1",
            host_source_ref, source_ref,
        )).map_err(|_| invalid("personal_appearance_source"))?;
        Ok(format!("pdi-appearance-{:x}", Sha256::digest(encoded)))
    }

    /// Shape construction only, after validating the original version-bound
    /// PDI authentication result. The policy generation is host-authenticated;
    /// neither a transfer response nor the receiver's local epoch supplies it.
    pub fn context_from_session(host: &crate::PdiHostSourceRefV1, source: &crate::PdiSoftwareSourceRefV1,
        session: &crate::RemoteAuthenticatedSession, now: u64) -> Result<AuthenticatedTransferContext, ContractValidationError> {
        session.validate()?;
        let source_id = Self::source_namespace(host, source)?;
        if session.kind != crate::RemoteAuthenticatedSessionKind::TrustedDevice
            || session.person_id != host.person_id || session.workspace_id != host.source_workspace_id
            || !session.granted_capabilities.iter().any(|capability| capability == "pdi.pixel_ai_appearance.v1")
            || now == 0 || now >= session.idle_expires_at_unix_ms || now >= session.expires_at_unix_ms {
            return Err(invalid("personal_appearance_session"));
        }
        let context = AuthenticatedTransferContext { source_id,
            actor: TransferActor::TrustedDevice { owner_id: session.person_id.clone(), device_id: session.device_id.clone() },
            session_binding: session.session_id.clone(), connection_epoch: session.policy_generation };
        context.validate()?;
        Ok(context)
    }

    pub fn object(&self) -> Result<TransferObjectRef, ContractValidationError> {
        self.validate()?;
        let encoded = serde_json::to_vec(&(
            "yichen.transfer.personal.appearance.object.v1", &self.host_source_ref,
            &self.source_ref, &self.content_version, &self.asset.asset_id,
        )).map_err(|_| invalid("personal_appearance_object"))?;
        Ok(TransferObjectRef {
            domain: "pixel.appearance".to_owned(),
            object_id: format!("personal-appearance-{:x}", Sha256::digest(encoded)),
            // Content selection is in object_id; version is the PNG digest.
            version: self.asset.sha256.clone(), binding_generation: 1,
        })
    }

    pub fn validate_task(&self, descriptor: &UnifiedTransferDescriptor,
        actor: &TransferActor) -> Result<(), ContractValidationError> {
        self.validate()?;
        descriptor.validate()?;
        actor.validate()?;
        let own_device=match actor{
            TransferActor::TrustedDevice {owner_id,device_id} if owner_id==&self.host_source_ref.person_id
                &&descriptor.identity.source_id==self.source_id()?=>Some((owner_id,device_id)),
            // The native Server owner separately proves its real workspace,
            // member, pixel read/export and exact current source checkpoint.
            TransferActor::ServerMember {..} if descriptor.direction==TransferDirection::Download=>None,
            _=>return Err(invalid("personal_appearance_actor")),
        };
        if descriptor.source.domain != "pixel.appearance" || descriptor.sink.domain != "pixel.appearance"
            || descriptor.source.version != self.asset.sha256 || descriptor.sink.version != self.asset.sha256
            || descriptor.total_bytes != self.asset.byte_length
            || descriptor.expected_sha256.as_ref() != Some(&self.asset.sha256) {
            return Err(invalid("personal_appearance_binding"));
        }
        let object = self.object()?;
        match descriptor.direction {
            TransferDirection::Download if descriptor.source == object => Ok(()),
            TransferDirection::Upload if descriptor.sink == object
                &&own_device.is_some_and(|(owner_id,device_id)|owner_id==&self.source_ref.person_id&&device_id==&self.source_ref.device_id)=>Ok(()),
            _ => Err(invalid("personal_appearance_direction")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferFileOverwrite {
    pub entry_ref: String,
    pub expected_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferReceiverIntent {
    pub preparation_id: String,
    pub device_id: String,
    pub storage_owner: String,
    pub destination: TransferObjectRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferEnqueueRequest {
    pub operation_id: String,
    pub resource: TransferResourceRequest,
    pub chunk_bytes: u32,
}

/// The authenticated capture and original Enqueue share one observation.
/// Missing is not an empty transfer; Ready contains the held immutable source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentUserDataPreparation {
    Missing {
        operation_id: String,
        request_fingerprint: String,
    },
    Ready {
        binding: TransferTaskBinding,
        ticket: TransferTaskTicket,
        task: TransferTaskStatus,
        request_fingerprint: String,
        prepared_fingerprint: String,
    },
}

/// Finite finalization metadata through the original component mutation owner.
/// Neither a receipt nor this deserialized reference grants member authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ComponentUserDataAtomicReplaceReferenceRequest {
    pub contract_version: u16,
    pub component_id: String,
    pub instance_id: String,
    pub relative_path: String,
    pub transfer_identity: UnifiedTransferIdentity,
    pub prepared_fingerprint: String,
}

impl ComponentUserDataAtomicReplaceReferenceRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != 1 { return Err(invalid("contract_version")); }
        validate_namespace("component_id", &self.component_id)?;
        id("instance_id", &self.instance_id)?;
        validate_component_user_data_transfer_path(&self.relative_path, false)?;
        self.transfer_identity.validate()?;
        validate_transfer_sha256(&self.prepared_fingerprint)
    }
}

/// A finite control entry, not a remote command proxy. Current actor/session
/// and domain rights are resolved by the authenticated server composition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferManagementRequest {
    Enqueue {
        request: TransferEnqueueRequest,
    },
    Query {
        identity: UnifiedTransferIdentity,
    },
    Queue {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        after_sequence: u64,
        limit: u32,
    },
    VerifiedRanges {
        identity: UnifiedTransferIdentity,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        after_offset: Option<u64>,
        limit: u32,
    },
    RenewTicket {
        identity: UnifiedTransferIdentity,
    },
    Pause {
        identity: UnifiedTransferIdentity,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
    },
    Resume {
        identity: UnifiedTransferIdentity,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
    },
    Cancel {
        identity: UnifiedTransferIdentity,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
    },
    FinishUpload {
        identity: UnifiedTransferIdentity,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        expected_revision: u64,
    },
    PrepareReceiverCommit {
        proof: TransferReceivedStreamProof,
    },
    ReceiverReceipt {
        proof: TransferSignedReceiverReceipt,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferTaskTicket {
    pub ticket_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "string"))]
    pub bearer: RemoteRegistrationSecret,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

/// Native transfer orchestration only; these context fields are not authority
/// when deserialized or cached, and are not a public queue projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferTaskBinding {
    pub descriptor: UnifiedTransferDescriptor,
    pub context: AuthenticatedTransferContext,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TransferTaskCategory {
    File,
    Appearance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferTaskOwner {
    pub member_id: String,
    pub display_name: Option<String>,
}

/// Shared rows only. Name visibility and owner visibility are independent,
/// current-domain decisions; opaque paths, tickets and device IDs stay absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferTaskStatus {
    pub identity: UnifiedTransferIdentity,
    pub category: TransferTaskCategory,
    pub direction: TransferDirection,
    pub state: UnifiedTransferState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub verified_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sent_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_sequence: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub display_name: Option<String>,
    pub owner: Option<TransferTaskOwner>,
    pub can_cancel: bool,
    pub error: Option<ErrorEnvelope>,
}

/// Exact host-verified upload facts, not a prefix inferred from progress and
/// not permission to send bytes while a task is paused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferVerifiedRangesPage {
    pub identity: UnifiedTransferIdentity,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub chunks: Vec<VerifiedTransferChunk>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_after_offset: Option<u64>,
}

/// The signer is the exact registered receiver device. A signature proves
/// that device made this claim, not that an arbitrary malicious client saved
/// bytes; trusted native adapters independently verify before signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferReceivedStreamClaims {
    pub protocol_version: u32,
    pub descriptor: UnifiedTransferDescriptor,
    pub context: AuthenticatedTransferContext,
    pub ticket_id: String,
    pub receiver: TransferReceiverIntent,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferReceivedStreamProof {
    pub claims: TransferReceivedStreamClaims,
    pub device_signature: String,
}

/// Durable source acceptance, not an expiring/general grant. This fact permits
/// no more reads and no different destination. A wire value becomes trusted
/// only through a current, authenticated and pinned control response/query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferReceiverCommitAcceptance {
    pub claims: TransferReceivedStreamClaims,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferReceiverReceiptClaims {
    pub protocol_version: u32,
    pub acceptance: TransferReceiverCommitAcceptance,
    pub receipt: TransferCommitReceipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferSignedReceiverReceipt {
    pub claims: TransferReceiverReceiptClaims,
    pub device_signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferManagementResponse {
    ComponentUserDataPrepared {
        preparation: ComponentUserDataPreparation,
    },
    Enqueued {
        binding: TransferTaskBinding,
        ticket: TransferTaskTicket,
        task: TransferTaskStatus,
    },
    Ticket {
        binding: TransferTaskBinding,
        ticket: TransferTaskTicket,
    },
    Task {
        task: TransferTaskStatus,
        acceptance: Option<TransferReceiverCommitAcceptance>,
        receipt: Option<TransferCommitReceipt>,
    },
    Queue {
        tasks: Vec<TransferTaskStatus>,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        next_sequence: Option<u64>,
    },
    VerifiedRanges {
        page: TransferVerifiedRangesPage,
    },
    ReceiverCommitAccepted {
        acceptance: TransferReceiverCommitAcceptance,
        task: TransferTaskStatus,
    },
}

impl TransferResourceRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::ConversationMediaUpload { binding, source } => {
                binding.validate()?;
                source.validate()?;
                if source.domain != "conversation.media" || source.version != binding.media_ref.sha256 {
                    return Err(invalid("conversation_media_source"));
                }
                Ok(())
            }
            Self::ConversationMediaDownload { binding, receiver } => {
                binding.validate()?;
                receiver.validate()?;
                if receiver.destination.domain != "conversation.media"
                    || receiver.destination.version != binding.media_ref.sha256 {
                    return Err(invalid("conversation_media_receiver"));
                }
                Ok(())
            }
            Self::FrameworkConversationMediaDownload {binding,receiver}=>{
                binding.validate()?;receiver.validate()?;
                if receiver.destination.domain!="conversation.media" || receiver.destination.version!=binding.media_ref.sha256 {
                    return Err(invalid("framework_conversation_media_receiver"));
                }
                Ok(())
            }
            Self::ConversationFileUpload { binding, source } => {
                binding.validate()?;
                source.validate()?;
                if source.domain != "conversation.media" || source.version != binding.file_ref.sha256 {
                    return Err(invalid("conversation_file_source"));
                }
                Ok(())
            }
            Self::ConversationFileDownload { binding, receiver } => {
                binding.validate()?;
                receiver.validate()?;
                if receiver.destination.domain != "conversation.media"
                    || receiver.destination.version != binding.file_ref.sha256 {
                    return Err(invalid("conversation_file_receiver"));
                }
                Ok(())
            }
            Self::FileDownload {
                entry_ref,
                expected_revision,
                receiver,
            } => {
                opaque("entry_ref", entry_ref)?;
                id("expected_revision", expected_revision)?;
                receiver.validate()
            }
            Self::FileUpload {
                parent_ref,
                name,
                overwrite,
                source,
                total_bytes,
            } => {
                opaque("parent_ref", parent_ref)?;
                if name.is_empty()
                    || name.len() > 1024
                    || matches!(name.as_str(), "." | "..")
                    || name
                        .chars()
                        .any(|c| c.is_control() || c == '/' || c == '\\')
                    || *total_bytes > 64 * 1024 * 1024 * 1024
                {
                    return Err(invalid("file_upload"));
                }
                if let Some(target) = overwrite {
                    opaque("entry_ref", &target.entry_ref)?;
                    id("expected_revision", &target.expected_revision)?;
                }
                source.validate()
            }
            Self::AppearanceDownload {
                member_id,
                version,
                asset_id,
                receiver,
            } => {
                id("member_id", member_id)?;
                id("version", version)?;
                id("asset_id", asset_id)?;
                receiver.validate()
            }
            Self::ComponentAssetUpload {
                component_id, instance_id, client_session_id, asset_id, display_name, source, total_bytes,
            } => {
                validate_namespace("component_id", component_id)?;
                id("instance_id", instance_id)?;
                id("client_session_id", client_session_id)?;
                id("asset_id", asset_id)?;
                if display_name.is_empty() || display_name.len() > 1024
                    || display_name.chars().any(char::is_control)
                    || *total_bytes > 64 * 1024 * 1024 * 1024
                {
                    return Err(invalid("component_asset_upload"));
                }
                source.validate()
            }
            Self::ComponentUserDataDownload {
                component_id, instance_id, client_session_id, relative_path, operation, receiver,
            } => {
                validate_namespace("component_id", component_id)?;
                id("instance_id", instance_id)?;
                id("client_session_id", client_session_id)?;
                validate_component_user_data_transfer_path(relative_path,
                    *operation == ComponentUserDataDownloadOperation::List)?;
                receiver.validate()?;
                if receiver.destination.domain != "system.local_file_manager" {
                    return Err(invalid("userdata_receiver"));
                }
                Ok(())
            }
            Self::ComponentUserDataAtomicReplaceUpload {
                component_id, instance_id, client_session_id, relative_path, source, total_bytes, sha256,
            } => {
                validate_namespace("component_id", component_id)?;
                id("instance_id", instance_id)?;
                id("client_session_id", client_session_id)?;
                validate_component_user_data_transfer_path(relative_path, false)?;
                source.validate()?;
                validate_transfer_sha256(sha256)?;
                if source.domain != COMPONENT_USER_DATA_TRANSFER_DOMAIN
                    || source.version != *sha256 || *total_bytes > COMPONENT_USER_DATA_TRANSFER_MAX_BYTES {
                    return Err(invalid("userdata_upload"));
                }
                Ok(())
            }
            Self::AppearanceUpload {
                version,
                asset_id,
                source,
            } => {
                id("version", version)?;
                id("asset_id", asset_id)?;
                source.validate()
            }
            Self::PersonalAppearanceDownload { source_ref, content_version, asset_id, receiver } => {
                validate_personal_appearance_resource(source_ref, content_version, asset_id)?;
                receiver.validate()?;
                if receiver.destination.domain != "pixel.appearance" {
                    return Err(invalid("personal_appearance_receiver"));
                }
                Ok(())
            }
            Self::PersonalAppearanceUpload { source_ref, content_version, asset_id, source } => {
                validate_personal_appearance_resource(source_ref, content_version, asset_id)?;
                source.validate()?;
                if source.domain != "pixel.appearance" {
                    return Err(invalid("personal_appearance_source"));
                }
                Ok(())
            }
        }
    }
}

fn validate_personal_appearance_resource(source_ref: &crate::PdiSoftwareSourceRefV1,
    content_version: &str, asset_id: &str) -> Result<(), ContractValidationError> {
    source_ref.validate()?;
    validate_transfer_sha256(content_version)?;
    if asset_id.len() != 32 || !asset_id.bytes().all(|byte|
        byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(invalid("asset_id"));
    }
    Ok(())
}
impl TransferReceiverIntent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        id("preparation_id", &self.preparation_id)?;
        id("device_id", &self.device_id)?;
        id("storage_owner", &self.storage_owner)?;
        self.destination.validate()
    }
}
impl TransferEnqueueRequest {
    /// Same bounded control request fingerprint stored by the original task.
    pub fn fingerprint(&self) -> Result<String, ContractValidationError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| invalid("enqueue_request"))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        id("operation_id", &self.operation_id)?;
        self.resource.validate()?;
        if self.chunk_bytes == 0 || self.chunk_bytes > TRANSFER_CHUNK_BYTES {
            return Err(invalid("chunk_bytes"));
        }
        Ok(())
    }
}

impl ComponentUserDataPreparation {
    /// Current actor/session authorization is checked by the authenticated
    /// transport. This additionally binds its facts to the exact finite call.
    pub fn validate_for(&self, request: &TransferEnqueueRequest) -> Result<(), ContractValidationError> {
        request.validate()?;
        let expected_fingerprint = request.fingerprint()?;
        match self {
            Self::Missing { operation_id, request_fingerprint } => {
                if operation_id != &request.operation_id || request_fingerprint != &expected_fingerprint
                    || !matches!(&request.resource, TransferResourceRequest::ComponentUserDataDownload {
                        operation: ComponentUserDataDownloadOperation::Read, ..
                    }) {
                    return Err(invalid("userdata_missing"));
                }
            }
            Self::Ready { binding, ticket, task, request_fingerprint, prepared_fingerprint } => {
                binding.descriptor.validate()?;
                binding.context.validate()?;
                id("ticket_id", &ticket.ticket_id)?;
                ticket.bearer.validate()?;
                validate_transfer_sha256(prepared_fingerprint)?;
                let descriptor = &binding.descriptor;
                if request_fingerprint != &expected_fingerprint
                    || descriptor.identity.idempotency_key != request.operation_id
                    || descriptor.identity.source_id != binding.context.source_id
                    || descriptor.chunk_bytes != request.chunk_bytes
                    || descriptor.expected_sha256.is_none()
                    || binding.expires_at_unix_ms == 0 || ticket.expires_at_unix_ms == 0
                    || task.identity != descriptor.identity || task.direction != descriptor.direction
                    || task.total_bytes != descriptor.total_bytes || task.verified_bytes > task.total_bytes
                    || task.sent_bytes > task.total_bytes || task.category != TransferTaskCategory::File
                    || task.revision == 0 || task.accepted_sequence == 0 {
                    return Err(invalid("userdata_ready"));
                }
                match &request.resource {
                    TransferResourceRequest::ComponentUserDataDownload { operation, receiver, .. } => {
                        if descriptor.direction != TransferDirection::Download
                            || descriptor.source.domain != COMPONENT_USER_DATA_TRANSFER_DOMAIN
                            || descriptor.source.version != *descriptor.expected_sha256.as_ref().expect("validated")
                            || descriptor.sink != receiver.destination
                            || descriptor.total_bytes > operation.max_bytes()
                            || !matches!(&binding.context.actor, TransferActor::ServerMember { device_id, .. }
                                if device_id == &receiver.device_id) {
                            return Err(invalid("userdata_download_binding"));
                        }
                    }
                    TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { source, total_bytes, sha256, .. } => {
                        if descriptor.direction != TransferDirection::Upload
                            || &descriptor.source != source || descriptor.total_bytes != *total_bytes
                            || descriptor.expected_sha256.as_ref() != Some(sha256)
                            || descriptor.sink.domain != COMPONENT_USER_DATA_TRANSFER_DOMAIN
                            || !matches!(&binding.context.actor, TransferActor::ServerMember { .. }) {
                            return Err(invalid("userdata_upload_binding"));
                        }
                    }
                    _ => return Err(invalid("userdata_resource")),
                }
            }
        }
        Ok(())
    }
}

/// The existing userdata path grammar; this is not a remote filesystem path.
pub fn validate_component_user_data_transfer_path(path: &str, allow_empty: bool) -> Result<(), ContractValidationError> {
    if path.is_empty() {
        return if allow_empty { Ok(()) } else { Err(invalid("relative_path")) };
    }
    let segments = path.split('/').collect::<Vec<_>>();
    if path.len() > 1_024 || segments.len() > 16 || segments.iter().any(|segment| {
        let stem = segment.split('.').next().unwrap_or_default().to_ascii_uppercase();
        segment.is_empty() || segment.len() > 128 || matches!(*segment, "." | "..")
            || segment.ends_with('.')
            || !segment.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    }) {
        return Err(invalid("relative_path"));
    }
    Ok(())
}
impl TransferManagementRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Enqueue { request } => request.validate(),
            Self::Query { identity } | Self::RenewTicket { identity } => identity.validate(),
            Self::Queue { limit, .. } => {
                if *limit > 0 && *limit <= 128 {
                    Ok(())
                } else {
                    Err(invalid("limit"))
                }
            }
            Self::VerifiedRanges { identity, expected_revision, limit, .. } => {
                identity.validate()?;
                positive("expected_revision", *expected_revision)?;
                if *limit == 0 || *limit > TRANSFER_VERIFIED_RANGES_PAGE_MAX {
                    return Err(invalid("limit"));
                }
                Ok(())
            }
            Self::Pause {
                identity,
                expected_revision,
            }
            | Self::Resume {
                identity,
                expected_revision,
            }
            | Self::Cancel {
                identity,
                expected_revision,
            }
            | Self::FinishUpload {
                identity,
                expected_revision,
            } => {
                identity.validate()?;
                positive("expected_revision", *expected_revision)
            }
            Self::PrepareReceiverCommit { proof } => proof.validate(),
            Self::ReceiverReceipt { proof } => proof.validate(),
        }
    }
}
impl TransferVerifiedRangesPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.identity.validate()?;
        positive("revision", self.revision)?;
        if self.chunks.len() > TRANSFER_VERIFIED_RANGES_PAGE_MAX as usize {
            return Err(invalid("chunks"));
        }
        let mut previous_end = None;
        for chunk in &self.chunks {
            validate_transfer_sha256(&chunk.sha256)?;
            let end = chunk.offset.checked_add(u64::from(chunk.length))
                .ok_or_else(|| invalid("chunks"))?;
            if chunk.length == 0 || chunk.length > TRANSFER_CHUNK_BYTES
                || previous_end.is_some_and(|previous| chunk.offset < previous)
            {
                return Err(invalid("chunks"));
            }
            previous_end = Some(end);
        }
        if self.next_after_offset.is_some()
            && self.next_after_offset != self.chunks.last().map(|chunk| chunk.offset)
        {
            return Err(invalid("next_after_offset"));
        }
        Ok(())
    }
}
impl TransferReceivedStreamClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.descriptor.validate()?;
        self.context.validate()?;
        self.receiver.validate()?;
        id("ticket_id", &self.ticket_id)?;
        validate_transfer_sha256(&self.sha256)?;
        if self.protocol_version != 1
            || self.descriptor.direction != TransferDirection::Download
            || self.descriptor.identity.source_id != self.context.source_id
            || self.receiver.destination != self.descriptor.sink
            || !match &self.context.actor {
                TransferActor::ServerMember { device_id, .. } => *device_id == self.receiver.device_id,
                TransferActor::TrustedDevice { device_id, .. } => *device_id == self.receiver.device_id
                    && self.descriptor.source.domain == self.descriptor.sink.domain
                    && match self.descriptor.source.domain.as_str() {
                        "pixel.appearance" => self.descriptor.total_bytes > 0 && self.descriptor.total_bytes <= 1_400_000,
                        "conversation.media" => self.descriptor.total_bytes <= crate::CONVERSATION_MEDIA_MAX_BYTES,
                        _ => false,
                    }
                    && self.descriptor.source.version == self.sha256
                    && self.descriptor.sink.version == self.sha256
                    && self.descriptor.expected_sha256.as_ref() == Some(&self.sha256),
                TransferActor::LocalCaller { .. } => false,
            }
            || self
                .descriptor
                .expected_sha256
                .as_ref()
                .is_some_and(|expected| *expected != self.sha256)
        {
            return Err(invalid("received_stream"));
        }
        Ok(())
    }
}
impl TransferReceivedStreamProof {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        signature(&self.device_signature)
    }
}
impl TransferReceiverCommitAcceptance {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        positive("accepted_revision", self.accepted_revision)?;
        positive("accepted_at_unix_ms", self.accepted_at_unix_ms)
    }
}
impl TransferReceiverReceiptClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.acceptance.validate()?;
        self.receipt.validate()?;
        let claim = &self.acceptance.claims;
        if self.protocol_version != 1
            || self.receipt.identity != claim.descriptor.identity
            || self.receipt.actor != claim.context.actor
            || self.receipt.storage_owner != claim.receiver.storage_owner
            || self.receipt.object.domain != claim.descriptor.sink.domain
            || self.receipt.object.object_id != claim.descriptor.sink.object_id
            || self.receipt.object.binding_generation != claim.descriptor.sink.binding_generation
            || self.receipt.size_bytes != claim.descriptor.total_bytes
            || self.receipt.sha256 != claim.sha256
        {
            return Err(invalid("receiver_receipt"));
        }
        Ok(())
    }
}
impl TransferSignedReceiverReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        signature(&self.device_signature)
    }
}
fn id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if value.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    Ok(())
}
fn opaque(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid(field));
    }
    Ok(())
}
fn signature(value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid("device_signature"));
    }
    Ok(())
}
fn positive(field: &'static str, value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        Err(invalid(field))
    } else {
        Ok(())
    }
}
fn invalid(field: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, "contains an invalid transfer control binding")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn userdata_read(operation: ComponentUserDataDownloadOperation) -> TransferEnqueueRequest {
        TransferEnqueueRequest { operation_id: "original-op".into(), chunk_bytes: 32 * 1024,
            resource: TransferResourceRequest::ComponentUserDataDownload {
                component_id: "yichen.reader".into(), instance_id: "original-instance".into(),
                client_session_id: "captured-session".into(), relative_path: "notes.json".into(), operation,
                receiver: TransferReceiverIntent { preparation_id: "original-receiver".into(),
                    device_id: "device".into(), storage_owner: "person".into(),
                    destination: TransferObjectRef { domain: "system.local_file_manager".into(),
                        object_id: "native-stage".into(), version: "native-revision".into(), binding_generation: 4 } },
            } }
    }

    fn userdata_ready(request: &TransferEnqueueRequest, size: u64) -> ComponentUserDataPreparation {
        let TransferResourceRequest::ComponentUserDataDownload { receiver, .. } = &request.resource else { unreachable!() };
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "workspace".into(),
                transfer_id: "actual-task".into(), idempotency_key: request.operation_id.clone() },
            direction: TransferDirection::Download,
            source: TransferObjectRef { domain: COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(),
                object_id: "captured-owner-source".into(), version: "a".repeat(64), binding_generation: 7 },
            sink: receiver.destination.clone(), total_bytes: size, chunk_bytes: request.chunk_bytes,
            checksum_algorithm: crate::TransferChecksumAlgorithm::Sha256, expected_sha256: Some("a".repeat(64)),
        };
        let task = TransferTaskStatus { identity: descriptor.identity.clone(), category: TransferTaskCategory::File,
            direction: descriptor.direction, state: UnifiedTransferState::Queued, total_bytes: size,
            verified_bytes: 0, sent_bytes: 0, accepted_sequence: 1, revision: 1,
            display_name: None, owner: None, can_cancel: false, error: None };
        ComponentUserDataPreparation::Ready {
            binding: TransferTaskBinding { descriptor, context: AuthenticatedTransferContext {
                source_id: "workspace".into(), actor: TransferActor::ServerMember {
                    member_id: "member".into(), device_id: receiver.device_id.clone() },
                session_binding: "current-auth-session".into(), connection_epoch: 2 }, expires_at_unix_ms: 100 },
            ticket: TransferTaskTicket { ticket_id: "ticket".into(),
                bearer: RemoteRegistrationSecret::new("b".repeat(64)).unwrap(), expires_at_unix_ms: 100 },
            task, request_fingerprint: request.fingerprint().unwrap(), prepared_fingerprint: "c".repeat(64),
        }
    }

    #[test]
    fn userdata_missing_is_same_read_observation_not_zero_size_task_or_list() {
        let request = userdata_read(ComponentUserDataDownloadOperation::Read);
        let missing = ComponentUserDataPreparation::Missing { operation_id: request.operation_id.clone(),
            request_fingerprint: request.fingerprint().unwrap() };
        missing.validate_for(&request).unwrap();
        assert!(missing.validate_for(&userdata_read(ComponentUserDataDownloadOperation::List)).is_err());
        let empty = userdata_ready(&request, 0);
        empty.validate_for(&request).unwrap();
        assert!(matches!(empty, ComponentUserDataPreparation::Ready { .. }));
        let mut changed = request.clone();
        changed.operation_id = "new-op".into();
        assert!(missing.validate_for(&changed).is_err());
        if let TransferResourceRequest::ComponentUserDataDownload { relative_path, .. } = &mut changed.resource {
            *relative_path = "another.json".into();
        }
        assert!(empty.validate_for(&changed).is_err());
    }

    #[test]
    fn userdata_ready_requires_actual_finite_source_direction_hash_and_receiver() {
        let request = userdata_read(ComponentUserDataDownloadOperation::Read);
        userdata_ready(&request, COMPONENT_USER_DATA_TRANSFER_MAX_BYTES).validate_for(&request).unwrap();
        assert!(userdata_ready(&request, COMPONENT_USER_DATA_TRANSFER_MAX_BYTES + 1).validate_for(&request).is_err());
        let list = userdata_read(ComponentUserDataDownloadOperation::List);
        userdata_ready(&list, COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES).validate_for(&list).unwrap();
        assert!(userdata_ready(&list, COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES + 1).validate_for(&list).is_err());
        for mutation in 0..5 {
            let mut ready = userdata_ready(&request, 1);
            let ComponentUserDataPreparation::Ready { binding, .. } = &mut ready else { unreachable!() };
            match mutation {
                0 => binding.descriptor.direction = TransferDirection::Upload,
                1 => binding.descriptor.source.domain = "component.file_asset".into(),
                2 => binding.descriptor.expected_sha256 = None,
                3 => binding.descriptor.sink.binding_generation += 1,
                _ => binding.context.actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "other-device".into() },
            }
            assert!(ready.validate_for(&request).is_err());
        }
    }

    #[test]
    fn userdata_upload_preserves_240kib_and_has_no_caller_paths_or_generic_asset_authority() {
        let mut resource = TransferResourceRequest::ComponentUserDataAtomicReplaceUpload {
            component_id: "yichen.reader".into(), instance_id: "original-instance".into(),
            client_session_id: "captured-session".into(), relative_path: "notes.json".into(),
            source: TransferObjectRef { domain: COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(),
                object_id: "owned-byte-stage".into(), version: "a".repeat(64), binding_generation: 9 },
            total_bytes: COMPONENT_USER_DATA_TRANSFER_MAX_BYTES, sha256: "a".repeat(64),
        };
        resource.validate().unwrap();
        let encoded = serde_json::to_vec(&resource).unwrap();
        assert!(encoded.len() < 64 * 1024);
        if let TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { total_bytes, source, .. } = &mut resource {
            *total_bytes += 1;
            assert!(*total_bytes > COMPONENT_USER_DATA_TRANSFER_MAX_BYTES);
            source.domain = "component.file_asset".into();
        }
        assert!(resource.validate().is_err());
        for path in ["../notes.json", "/notes.json", "C:/owner", "CON", "a//b", "a."] {
            assert!(validate_component_user_data_transfer_path(path, false).is_err());
        }
        assert!(validate_component_user_data_transfer_path("", true).is_ok());
        assert!(validate_component_user_data_transfer_path("", false).is_err());
        let mut value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        value["member_id"] = "other-member".into();
        assert!(serde_json::from_value::<TransferResourceRequest>(value).is_err());
    }

    #[test]
    fn userdata_list_bound_counts_utf8_and_json_escaping_not_name_characters() {
        let names = ["\u{1f642}".repeat(128), "\u{0}\"\\\n".repeat(32)];
        for name in names {
            assert_eq!(name.chars().count(), 128);
            let entries: Vec<_> = (0..4096).map(|_| serde_json::json!({"name":name,
                "kind":"directory","size_bytes":null})).collect();
            let bytes = serde_json::to_vec(&serde_json::json!({"entries":entries})).unwrap();
            assert!(bytes.len() > 176 * 1024);
            assert!(bytes.len() as u64 <= COMPONENT_USER_DATA_LIST_TRANSFER_MAX_BYTES);
        }
    }
    #[test]
    fn finite_control_rejects_arbitrary_command_path_and_cached_identity_fields() {
        for json in [
            r#"{"action":"invoke","command":"delete"}"#,
            r#"{"action":"queue","after_sequence":0,"limit":1,"owner":true}"#,
            r#"{"action":"queue","after_sequence":0,"limit":1,"path":"C:\\Users"}"#,
        ] {
            assert!(serde_json::from_str::<TransferManagementRequest>(json).is_err());
        }
        assert!(
            TransferManagementRequest::Queue {
                after_sequence: 0,
                limit: 129
            }
            .validate()
            .is_err()
        );
    }
    #[test]
    fn bearer_debug_never_prints_the_raw_ticket() {
        let ticket = TransferTaskTicket {
            ticket_id: "ticket".into(),
            bearer: RemoteRegistrationSecret::new("a".repeat(64)).unwrap(),
            expires_at_unix_ms: 100,
        };
        assert!(!format!("{ticket:?}").contains(&"a".repeat(64)));
        assert_eq!(
            serde_json::to_value(ticket).unwrap()["bearer"],
            "a".repeat(64)
        );
    }

    #[test]
    fn verified_range_pages_are_finite_ordered_facts_not_an_aggregate_prefix() {
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
            transfer_id: "task".into(), idempotency_key: "operation".into() };
        let action = TransferManagementRequest::VerifiedRanges { identity: identity.clone(),
            expected_revision: 4, after_offset: Some(0), limit: 256 };
        assert!(action.validate().is_ok());
        for limit in [0, 257] {
            assert!(TransferManagementRequest::VerifiedRanges { identity: identity.clone(),
                expected_revision: 4, after_offset: None, limit }.validate().is_err());
        }
        let mut page = TransferVerifiedRangesPage { identity, revision: 4,
            chunks: vec![VerifiedTransferChunk { offset: 0, length: 4, sha256: "a".repeat(64) },
                VerifiedTransferChunk { offset: 12, length: 4, sha256: "b".repeat(64) }], next_after_offset: Some(12) };
        page.validate().unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() < 128 * 1024);
        page.next_after_offset = Some(4);
        assert!(page.validate().is_err());
        page.next_after_offset = None;
        page.chunks[1].offset = 2;
        assert!(page.validate().is_err());
        page.chunks[1].offset = u64::MAX;
        assert!(page.validate().is_err());
        page.chunks[1].offset = 12;
        page.chunks[1].sha256 = "invalid".into();
        assert!(page.validate().is_err());
    }

    #[test]
    fn conversation_media_received_stream_preserves_trusted_device_domain_and_integrity_bounds() {
        let object = TransferObjectRef {domain:"conversation.media".into(),object_id:"a".repeat(32),
            version:"b".repeat(64),binding_generation:1};
        let claims = TransferReceivedStreamClaims {
            protocol_version:1,
            descriptor:UnifiedTransferDescriptor {identity:UnifiedTransferIdentity {protocol_version:1,
                source_id:"original-personal-source".into(),transfer_id:"original-task".into(),idempotency_key:"original-operation".into()},
                direction:TransferDirection::Download,source:object.clone(),sink:object.clone(),
                total_bytes:crate::CONVERSATION_MEDIA_MAX_BYTES,chunk_bytes:65_536,
                checksum_algorithm:crate::TransferChecksumAlgorithm::Sha256,expected_sha256:Some(object.version.clone())},
            context:AuthenticatedTransferContext {source_id:"original-personal-source".into(),
                actor:TransferActor::TrustedDevice {owner_id:"c".repeat(64),device_id:"d".repeat(32)},
                session_binding:"current-short-session".into(),connection_epoch:1},
            ticket_id:"original-ticket".into(),receiver:TransferReceiverIntent {preparation_id:"original-stage".into(),
                storage_owner:"original-storage-owner".into(),device_id:"d".repeat(32),destination:object},sha256:"b".repeat(64),
        };
        claims.validate().unwrap();
        for field in 0..11 {
            let mut wrong = claims.clone();
            match field {
                0 => wrong.receiver.device_id = "e".repeat(32),
                1 => wrong.descriptor.source.domain = "pixel.appearance".into(),
                2 => {wrong.descriptor.sink.domain = "pixel.appearance".into();wrong.receiver.destination = wrong.descriptor.sink.clone();}
                3 => {wrong.descriptor.source.domain = "component.file_asset".into();wrong.descriptor.sink.domain = "component.file_asset".into();
                    wrong.receiver.destination = wrong.descriptor.sink.clone();}
                4 => wrong.descriptor.total_bytes += 1,
                5 => wrong.descriptor.source.version = "e".repeat(64),
                6 => {wrong.descriptor.sink.version = "e".repeat(64);wrong.receiver.destination = wrong.descriptor.sink.clone();}
                7 => wrong.descriptor.expected_sha256 = None,
                8 => wrong.receiver.destination.object_id = "e".repeat(32),
                9 => wrong.context.source_id = "other-source".into(),
                _ => wrong.descriptor.direction = TransferDirection::Upload,
            }
            assert!(wrong.validate().is_err(), "changed received-stream field {field}");
        }
        let mut empty_file = claims.clone();
        empty_file.descriptor.total_bytes = 0;
        empty_file.sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into();
        empty_file.descriptor.source.version = empty_file.sha256.clone();
        empty_file.descriptor.sink.version = empty_file.sha256.clone();
        empty_file.descriptor.expected_sha256 = Some(empty_file.sha256.clone());
        empty_file.receiver.destination = empty_file.descriptor.sink.clone();
        let binding = crate::ConversationMediaTransferBindingV1::FileDownload {
            binding: crate::ConversationFileDownloadBindingV1 {
                version: 1, scope: crate::PdiRelayScopeV1::Personal { workspace_id: "workspace".into() },
                conversation_id: "e".repeat(32), message_id: "f".repeat(32),
                file_ref: crate::ConversationFileRefV1 { version: 1, file_id: empty_file.descriptor.source.object_id.clone(),
                    sha256: empty_file.sha256.clone(), byte_length: 0, mime_type: "application/octet-stream".into() },
            },
        };
        binding.validate_task(&empty_file.descriptor, &empty_file.context.actor).unwrap();
        empty_file.validate().unwrap();
        for field in 0..3 {
            let mut wrong = empty_file.clone();
            match field {
                0 => wrong.sha256 = "e".repeat(64),
                1 => wrong.receiver.device_id = "e".repeat(32),
                _ => wrong.context.source_id = "other-source".into(),
            }
            assert!(wrong.validate().is_err(), "changed empty-file proof field {field}");
        }
        let image = crate::ConversationMediaTransferBindingV1::Download {
            binding: crate::ConversationMediaDownloadBindingV1 {
                version: 1, scope: binding.scope().clone(), conversation_id: "e".repeat(32), message_id: "f".repeat(32),
                media_ref: crate::ConversationMediaRefV1 { version: 1, media_id: empty_file.descriptor.source.object_id.clone(),
                    sha256: empty_file.sha256.clone(), byte_length: 0, mime_type: "image/png".into(),
                    width: 1, height: 1, animated: false },
            },
        };
        assert!(image.validate_task(&empty_file.descriptor, &empty_file.context.actor).is_err());
        let mut appearance = claims;
        appearance.descriptor.source.domain = "pixel.appearance".into();
        appearance.descriptor.sink.domain = "pixel.appearance".into();
        appearance.receiver.destination = appearance.descriptor.sink.clone();
        appearance.descriptor.total_bytes = 1_400_000;
        appearance.validate().unwrap();
        appearance.descriptor.total_bytes += 1;
        assert!(appearance.validate().is_err(), "appearance retains its original byte limit");
        appearance.descriptor.total_bytes = 0;
        assert!(appearance.validate().is_err(), "appearance retains its original nonempty requirement");
    }

    #[test]
    fn personal_appearance_binding_preserves_full_sources_and_restricts_trusted_device_claims() {
        let binding = PersonalAppearanceTransferBinding {
            host_source_ref: crate::PdiHostSourceRefV1 { person_id:"a".repeat(64),device_id:"b".repeat(32),source_workspace_id:"host/original".into() },
            source_ref: crate::PdiSoftwareSourceRefV1 { person_id:"a".repeat(64),device_id:"c".repeat(32),
                source_workspace_id:"source/original".into(),software_id:"beichen".into() },
            content_version:"d".repeat(64),asset:PersonalAppearanceTransferAsset {asset_id:"e".repeat(32),sha256:"f".repeat(64),
                byte_length:42,mime_type:"image/png".into()},
        };
        binding.validate().unwrap();
        let object=binding.object().unwrap();
        assert_eq!(object.version,binding.asset.sha256);
        assert_eq!(object.binding_generation,1);
        for field in 0..5 {
            let mut other=binding.clone();
            match field {0=>other.host_source_ref.device_id="0".repeat(32),1=>other.host_source_ref.source_workspace_id.push('x'),
                2=>other.source_ref.source_workspace_id.push('x'),3=>other.content_version="0".repeat(64),_=>other.asset.asset_id="0".repeat(32)}
            assert_ne!(object,other.object().unwrap());
            if field<3 {assert_ne!(binding.source_id().unwrap(),other.source_id().unwrap());}
        }
        let actor=TransferActor::TrustedDevice {owner_id:"a".repeat(64),device_id:"1".repeat(32)};
        let destination=TransferObjectRef {object_id:"native-local-stage".into(),..object.clone()};
        let descriptor=UnifiedTransferDescriptor {identity:UnifiedTransferIdentity {protocol_version:1,source_id:binding.source_id().unwrap(),
            transfer_id:"original-task".into(),idempotency_key:"original-op".into()},direction:TransferDirection::Download,
            source:object,sink:destination.clone(),total_bytes:42,chunk_bytes:32768,checksum_algorithm:crate::TransferChecksumAlgorithm::Sha256,
            expected_sha256:Some(binding.asset.sha256.clone())};
        binding.validate_task(&descriptor,&actor).unwrap();
        let claims=TransferReceivedStreamClaims {protocol_version:1,descriptor:descriptor.clone(),
            context:AuthenticatedTransferContext {source_id:binding.source_id().unwrap(),actor:actor.clone(),session_binding:"authenticated-session".into(),connection_epoch:7},
            ticket_id:"original-ticket".into(),receiver:TransferReceiverIntent {preparation_id:"original-stage".into(),
                storage_owner:"original-storage-owner".into(),device_id:"1".repeat(32),destination},sha256:binding.asset.sha256.clone()};
        claims.validate().unwrap();
        let mut wrong=claims.clone();wrong.receiver.device_id="2".repeat(32);assert!(wrong.validate().is_err());
        let mut wrong=claims.clone();wrong.descriptor.source.domain="component.file_asset".into();assert!(wrong.validate().is_err());
        let mut wrong=claims.clone();wrong.descriptor.sink.domain="system.local_file_manager".into();wrong.receiver.destination=wrong.descriptor.sink.clone();
        assert!(wrong.validate().is_err());
        let mut wrong=descriptor.clone();wrong.identity.source_id="foreign-host".into();assert!(binding.validate_task(&wrong,&actor).is_err());
        let mut upload=descriptor;upload.direction=TransferDirection::Upload;upload.sink=binding.object().unwrap();upload.source=claims.receiver.destination;
        assert!(binding.validate_task(&upload,&actor).is_err());
        binding.validate_task(&upload,&TransferActor::TrustedDevice {owner_id:"a".repeat(64),device_id:"c".repeat(32)}).unwrap();
        let member=TransferActor::ServerMember {member_id:"actual-server-member".into(),device_id:"actual-server-device".into()};
        let mut server=claims.descriptor.clone();server.identity.source_id="original-published-server-workspace".into();
        binding.validate_task(&server,&member).unwrap();
        assert!(binding.validate_task(&upload,&member).is_err(),"Server members never publish Personal assets");
        server.direction=TransferDirection::LocalCopy;assert!(binding.validate_task(&server,&member).is_err());
        server.direction=TransferDirection::Download;server.source.domain="component.file_asset".into();assert!(binding.validate_task(&server,&member).is_err());
        let mut wire=serde_json::to_value(TransferResourceRequest::PersonalAppearanceUpload {source_ref:binding.source_ref,
            content_version:binding.content_version,asset_id:binding.asset.asset_id,source:upload.source}).unwrap();
        wire["member_id"]="forged".into();assert!(serde_json::from_value::<TransferResourceRequest>(wire).is_err());
    }
}
