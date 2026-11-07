use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, ErrorEnvelope, TaskProgress};

pub const TRANSFER_CHUNK_BYTES: u32 = 1_048_576;
pub const TRANSFER_DEFAULT_CONCURRENCY: u32 = 2;
pub const UNIFIED_TRANSFER_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferCapabilities {
    pub protocol_version: u32,
    pub max_chunk_bytes: u32,
    pub max_parallel_files: u32,
    pub max_in_flight_chunks: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub max_in_flight_bytes: u64,
    pub checksum_algorithm: TransferChecksumAlgorithm,
}

impl TransferCapabilities {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.protocol_version != UNIFIED_TRANSFER_PROTOCOL_VERSION
            || self.max_chunk_bytes == 0
            || self.max_chunk_bytes > TRANSFER_CHUNK_BYTES
            || self.max_parallel_files == 0
            || self.max_in_flight_chunks < self.max_parallel_files
            || self.max_in_flight_bytes < u64::from(self.max_chunk_bytes)
        {
            return Err(ContractValidationError::new(
                "transfer_capabilities",
                "contains unsupported version or invalid bounds",
            ));
        }
        Ok(())
    }

    pub fn negotiate(&self, peer: &Self) -> Result<Self, ContractValidationError> {
        self.validate()?;
        peer.validate()?;
        Ok(Self {
            protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
            max_chunk_bytes: self.max_chunk_bytes.min(peer.max_chunk_bytes),
            max_parallel_files: self.max_parallel_files.min(peer.max_parallel_files),
            max_in_flight_chunks: self.max_in_flight_chunks.min(peer.max_in_flight_chunks),
            max_in_flight_bytes: self.max_in_flight_bytes.min(peer.max_in_flight_bytes),
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        })
    }
}

/// Data only: deserializing this context never authenticates an actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferActor {
    LocalCaller {
        caller_id: String,
        device_id: String,
    },
    ServerMember {
        member_id: String,
        device_id: String,
    },
    TrustedDevice {
        owner_id: String,
        device_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct UnifiedTransferIdentity {
    pub protocol_version: u32,
    pub source_id: String,
    pub transfer_id: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct AuthenticatedTransferContext {
    pub source_id: String,
    pub actor: TransferActor,
    pub session_binding: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub connection_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferObjectRef {
    pub domain: String,
    pub object_id: String,
    pub version: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub binding_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TransferChecksumAlgorithm {
    Sha256,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct UnifiedTransferDescriptor {
    pub identity: UnifiedTransferIdentity,
    pub direction: TransferDirection,
    pub source: TransferObjectRef,
    pub sink: TransferObjectRef,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_bytes: u64,
    pub chunk_bytes: u32,
    pub checksum_algorithm: TransferChecksumAlgorithm,
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum UnifiedTransferState {
    Queued,
    Admitted,
    Transferring,
    Verifying,
    Committing,
    Completed,
    Paused,
    Disconnected,
    Failed,
    Cancelled,
    Revoked,
    EffectUncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct VerifiedTransferChunk {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub length: u32,
    pub sha256: String,
}

/// Persistence is supplied by the host journal, not by this serializable shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferResumeState {
    pub descriptor: UnifiedTransferDescriptor,
    pub actor: TransferActor,
    pub staging_id: String,
    pub state: UnifiedTransferState,
    pub verified_chunks: Vec<VerifiedTransferChunk>,
    pub verified_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TransferCommitStatus {
    Committed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct TransferCommitReceipt {
    pub identity: UnifiedTransferIdentity,
    pub status: TransferCommitStatus,
    pub object: TransferObjectRef,
    /// Actual storage principal/host, verified against the trusted sink port.
    /// This is not the module namespace in TransferObjectRef::domain and never
    /// becomes authoritative merely because a client supplied this JSON.
    pub storage_owner: String,
    pub actor: TransferActor,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub sha256: String,
    pub receipt_id: String,
}

impl TransferActor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let (id, device) = match self {
            Self::LocalCaller {
                caller_id,
                device_id,
            } => (caller_id, device_id),
            Self::ServerMember {
                member_id,
                device_id,
            } => (member_id, device_id),
            Self::TrustedDevice {
                owner_id,
                device_id,
            } => (owner_id, device_id),
        };
        validate_identifier("actor_id", id)?;
        validate_identifier("device_id", device)
    }
}

impl UnifiedTransferIdentity {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.protocol_version != UNIFIED_TRANSFER_PROTOCOL_VERSION {
            return Err(ContractValidationError::new(
                "protocol_version",
                "is unsupported",
            ));
        }
        validate_identifier("source_id", &self.source_id)?;
        validate_identifier("transfer_id", &self.transfer_id)?;
        validate_identifier("idempotency_key", &self.idempotency_key)
    }
}

/// Correlates an original operation; it does not authenticate the actor.
pub fn canonical_transfer_identity(
    source_id: &str,
    actor: &TransferActor,
    operation_id: &str,
) -> Result<UnifiedTransferIdentity, ContractValidationError> {
    validate_identifier("source_id", source_id)?;
    actor.validate()?;
    validate_identifier("idempotency_key", operation_id)?;
    let bytes = serde_json::to_vec(&(source_id, actor, operation_id)).map_err(|_| {
        ContractValidationError::new("transfer_identity", "could not encode the original identity")
    })?;
    Ok(UnifiedTransferIdentity {
        protocol_version: UNIFIED_TRANSFER_PROTOCOL_VERSION,
        source_id: source_id.to_owned(),
        transfer_id: format!("{:x}", Sha256::digest(bytes)),
        idempotency_key: operation_id.to_owned(),
    })
}

impl AuthenticatedTransferContext {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("source_id", &self.source_id)?;
        self.actor.validate()?;
        validate_identifier("session_binding", &self.session_binding)?;
        positive("connection_epoch", self.connection_epoch)
    }
}

impl TransferObjectRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        crate::validation::validate_namespace("domain", &self.domain)?;
        validate_identifier("object_id", &self.object_id)?;
        validate_identifier("version", &self.version)?;
        positive("binding_generation", self.binding_generation)
    }
}

impl UnifiedTransferDescriptor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.identity.validate()?;
        self.source.validate()?;
        self.sink.validate()?;
        if self.chunk_bytes == 0 || self.chunk_bytes > TRANSFER_CHUNK_BYTES {
            return Err(ContractValidationError::new(
                "chunk_bytes",
                "is outside supported bounds",
            ));
        }
        if let Some(digest) = &self.expected_sha256 {
            validate_transfer_sha256(digest)?;
        }
        Ok(())
    }

    pub fn chunk_length(&self, offset: u64) -> Result<u32, ContractValidationError> {
        self.validate()?;
        if offset >= self.total_bytes || offset % u64::from(self.chunk_bytes) != 0 {
            return Err(ContractValidationError::new(
                "offset",
                "is not a chunk boundary",
            ));
        }
        Ok((self.total_bytes - offset).min(u64::from(self.chunk_bytes)) as u32)
    }
}

impl TransferResumeState {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.descriptor.validate()?;
        self.actor.validate()?;
        validate_identifier("staging_id", &self.staging_id)?;
        positive("expires_at_unix_ms", self.expires_at_unix_ms)?;
        if let Some(digest) = &self.verified_sha256 {
            validate_transfer_sha256(digest)?;
        }
        if matches!(
            self.state,
            UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        ) && self.verified_sha256.is_none()
        {
            return Err(ContractValidationError::new(
                "verified_sha256",
                "is required after verification",
            ));
        }
        let mut previous_end = 0;
        for chunk in &self.verified_chunks {
            if chunk.offset < previous_end
                || self.descriptor.chunk_length(chunk.offset)? != chunk.length
            {
                return Err(ContractValidationError::new(
                    "verified_chunks",
                    "contains conflicting ranges",
                ));
            }
            validate_transfer_sha256(&chunk.sha256)?;
            previous_end = chunk.offset + u64::from(chunk.length);
        }
        Ok(())
    }
}

impl TransferCommitReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.identity.validate()?;
        self.object.validate()?;
        self.actor.validate()?;
        validate_identifier("storage_owner", &self.storage_owner)?;
        validate_identifier("receipt_id", &self.receipt_id)?;
        validate_transfer_sha256(&self.sha256)
    }
}

pub fn validate_transfer_sha256(value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ContractValidationError::new(
            "sha256",
            "must be lowercase SHA-256 hex",
        ));
    }
    Ok(())
}

fn positive(field: &'static str, value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        return Err(ContractValidationError::new(field, "must be positive"));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    LocalCopy,
    Upload,
    Download,
    DeviceCopy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    Created,
    Queued,
    Transferring,
    Paused,
    Verifying,
    Committing,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LocalTransferRequest {
    pub transfer_id: String,
    pub source_reference_id: String,
    pub target_reference_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteDownloadRequest {
    pub transfer_id: String,
    pub source_workspace_id: String,
    pub source_object_id: String,
    pub target_reference_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TransferRecord {
    pub transfer_id: String,
    pub job_id: String,
    pub direction: TransferDirection,
    pub state: TransferState,
    pub source_reference_id: String,
    pub target_reference_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub progress: TaskProgress,
    pub error: Option<ErrorEnvelope>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

impl LocalTransferRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("transfer_id", &self.transfer_id)?;
        validate_identifier("source_reference_id", &self.source_reference_id)?;
        validate_identifier("target_reference_id", &self.target_reference_id)?;
        if self.source_reference_id == self.target_reference_id {
            return Err(ContractValidationError::new(
                "target_reference_id",
                "must differ from source",
            ));
        }
        Ok(())
    }
}

impl RemoteDownloadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("transfer_id", &self.transfer_id)?;
        validate_identifier("source_workspace_id", &self.source_workspace_id)?;
        validate_identifier("source_object_id", &self.source_object_id)?;
        validate_identifier("target_reference_id", &self.target_reference_id)
    }
}

impl TransferRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("transfer_id", &self.transfer_id)?;
        validate_identifier("job_id", &self.job_id)?;
        validate_identifier("source_reference_id", &self.source_reference_id)?;
        validate_identifier("target_reference_id", &self.target_reference_id)?;
        self.progress.validate()?;
        if self.revision == 0
            || self.progress.total_units != Some(self.size_bytes)
            || (self.state == TransferState::Failed) != self.error.is_some()
        {
            return Err(ContractValidationError::new(
                "transfer_record",
                "contains inconsistent state, progress, error, or revision",
            ));
        }
        if let Some(error) = &self.error {
            error.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod canonical_identity_tests {
    use super::*;

    #[test]
    fn identity_preserves_original_tuple_bytes_and_exact_actor_operation() {
        let actor = TransferActor::ServerMember {
            member_id: "member-a".to_owned(), device_id: "device-a".to_owned(),
        };
        let original = br#"["workspace",{"kind":"server_member","member_id":"member-a","device_id":"device-a"},"operation"]"#;
        let identity = canonical_transfer_identity("workspace", &actor, "operation").unwrap();
        assert_eq!(identity.protocol_version, 1);
        assert_eq!(identity.source_id, "workspace");
        assert_eq!(identity.idempotency_key, "operation");
        assert_eq!(identity.transfer_id, format!("{:x}", Sha256::digest(original)));
        assert_eq!(canonical_transfer_identity("workspace", &actor, "operation").unwrap(), identity);
        for alternate in [
            TransferActor::ServerMember { member_id: "member-b".to_owned(), device_id: "device-a".to_owned() },
            TransferActor::ServerMember { member_id: "member-a".to_owned(), device_id: "device-b".to_owned() },
            TransferActor::LocalCaller { caller_id: "member-a".to_owned(), device_id: "device-a".to_owned() },
            TransferActor::TrustedDevice { owner_id: "member-a".to_owned(), device_id: "device-a".to_owned() },
        ] {
            assert_ne!(canonical_transfer_identity("workspace", &alternate, "operation").unwrap(), identity);
        }
        assert_ne!(canonical_transfer_identity("other-workspace", &actor, "operation").unwrap(), identity);
        assert_ne!(canonical_transfer_identity("workspace", &actor, "other-operation").unwrap(), identity);
    }

    #[test]
    fn invalid_correlation_inputs_are_rejected_without_a_new_identity() {
        let actor = TransferActor::ServerMember {
            member_id: "member".to_owned(), device_id: "device".to_owned(),
        };
        assert!(canonical_transfer_identity("", &actor, "operation").is_err());
        assert!(canonical_transfer_identity("workspace", &actor, "").is_err());
        let invalid_actor = TransferActor::ServerMember { member_id: String::new(), device_id: "device".to_owned() };
        assert!(canonical_transfer_identity("workspace", &invalid_actor, "operation").is_err());
    }
}
