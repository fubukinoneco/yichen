use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    TransferCommitReceipt, TransferDirection, TransferReceiverIntent, UnifiedTransferDescriptor,
};
use yichen_interconnect::client::ClientError;
use yichen_transfer::core::SourceSnapshot;

use super::consumer::lower_hex;
use super::{
    CapturedUserDataCall, USER_DATA_BRIDGE_BYTES, USER_DATA_BULK_DOMAIN, USER_DATA_LIST_MAX_BYTES,
    USER_DATA_MAX_BYTES, UserDataBulkKind,
};

/// Created only for an authenticated Ready capture. Missing is the original
/// read observation and has neither this value nor a zero-byte transfer.
pub(crate) struct CapturedUserDataDownload {
    call: CapturedUserDataCall,
    source: SourceSnapshot,
    sha256: String,
    host_prepared_fingerprint: String,
    native_result_id: String,
    reference: UserDataResultReference,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserDataResultReference {
    pub(crate) result_ref: String,
    pub(crate) kind: UserDataResultKind,
    pub(crate) size_bytes: u32,
    pub(crate) sha256: String,
    pub(crate) prepared_fingerprint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UserDataResultKind {
    FileBytes,
    ListJson,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserDataResultChunk {
    pub(crate) result_ref: String,
    pub(crate) offset: u32,
    pub(crate) next_offset: u32,
    pub(crate) size_bytes: u32,
    pub(crate) sha256: String,
    pub(crate) prepared_fingerprint: String,
    pub(crate) bytes: Vec<u8>,
}

impl CapturedUserDataDownload {
    /// All source fields are the original Host owner capture, not JavaScript
    /// arguments, a name-based guess, or a later observation of the path.
    pub(crate) fn new(
        call: CapturedUserDataCall,
        source: SourceSnapshot,
        sha256: String,
        host_prepared_fingerprint: String,
    ) -> Result<Self, ClientError> {
        let max_bytes = match call.binding.kind {
            UserDataBulkKind::Read => USER_DATA_MAX_BYTES,
            UserDataBulkKind::List => USER_DATA_LIST_MAX_BYTES,
            UserDataBulkKind::AtomicReplace => return Err("transfer.conflict".into()),
        };
        source
            .object
            .validate()
            .map_err(|_| "transfer.invalid_request")?;
        if source.object.domain != USER_DATA_BULK_DOMAIN
            || source.object.version != sha256
            || source.total_bytes > max_bytes as u64
            || !lower_hex(&sha256, 64)
            || !lower_hex(&host_prepared_fingerprint, 64)
        {
            return Err("transfer.invalid_request".into());
        }
        let native_result_id = call.receiver_result_id()?;
        let prepared_fingerprint = fingerprint(&(
            &call.binding,
            &source.object,
            source.total_bytes,
            &sha256,
            &host_prepared_fingerprint,
        ))?;
        let result_ref = fingerprint(&("completed-result", &prepared_fingerprint))?;
        let reference = UserDataResultReference {
            result_ref,
            kind: match call.binding.kind {
                UserDataBulkKind::Read => UserDataResultKind::FileBytes,
                UserDataBulkKind::List => UserDataResultKind::ListJson,
                UserDataBulkKind::AtomicReplace => unreachable!("rejected above"),
            },
            size_bytes: source.total_bytes as u32,
            sha256: sha256.clone(),
            prepared_fingerprint,
        };
        Ok(Self {
            call,
            source,
            sha256,
            host_prepared_fingerprint,
            native_result_id,
            reference,
        })
    }

    pub(crate) fn call(&self) -> &CapturedUserDataCall {
        &self.call
    }
    pub(crate) fn source(&self) -> &SourceSnapshot {
        &self.source
    }
    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }
    pub(crate) fn host_prepared_fingerprint(&self) -> &str {
        &self.host_prepared_fingerprint
    }
    pub(crate) fn result_id(&self) -> &str {
        &self.native_result_id
    }
    pub(crate) fn reference(&self) -> &UserDataResultReference {
        &self.reference
    }
}

/// Metadata over the existing durable receiver and Host-confirmed receipt.
/// It owns no body copy, journal, file authority, network loop or work quota.
pub(crate) struct VerifiedUserDataResult {
    prepared: CapturedUserDataDownload,
    descriptor: UnifiedTransferDescriptor,
    receiver: TransferReceiverIntent,
    receipt: TransferCommitReceipt,
    record_id: String,
    entity_fingerprint: String,
}

impl VerifiedUserDataResult {
    /// Call only from the original DownloadDriver's Host-confirmed completion.
    /// The recorded descriptor and receiver must be the original Bound facts.
    pub(crate) fn from_original_completion(
        prepared: CapturedUserDataDownload,
        descriptor: UnifiedTransferDescriptor,
        receiver: TransferReceiverIntent,
        receipt: TransferCommitReceipt,
        record_id: String,
        entity_fingerprint: String,
    ) -> Result<Self, ClientError> {
        descriptor
            .validate()
            .map_err(|_| "transfer.invalid_request")?;
        receipt.validate().map_err(|_| "transfer.invalid_request")?;
        receiver
            .validate()
            .map_err(|_| "transfer.invalid_request")?;
        if descriptor.direction != TransferDirection::Download
            || descriptor.identity.source_id != prepared.call.binding.source_id
            || descriptor.identity.idempotency_key != prepared.call.binding.operation_id
            || descriptor.source != prepared.source.object
            || descriptor.total_bytes != prepared.source.total_bytes
            || descriptor.expected_sha256.as_deref() != Some(prepared.sha256.as_str())
            || descriptor.sink != receiver.destination
            || descriptor.sink.domain != "system.local_file_manager"
            || receipt.identity != descriptor.identity
            || receipt.actor != prepared.call.binding.actor
            || receipt.storage_owner != receiver.storage_owner
            || receipt.size_bytes != descriptor.total_bytes
            || receipt.sha256 != prepared.sha256
            || receipt.object.domain != descriptor.sink.domain
            || receipt.object.object_id != descriptor.sink.object_id
            || receipt.object.binding_generation != descriptor.sink.binding_generation
            || record_id.is_empty()
            || !lower_hex(&entity_fingerprint, 64)
        {
            return Err("transfer.conflict".into());
        }
        let yichen_contracts::TransferActor::ServerMember { device_id, .. } = &receipt.actor else {
            return Err("transfer.conflict".into());
        };
        if device_id != &receiver.device_id {
            return Err("transfer.conflict".into());
        }
        Ok(Self {
            prepared,
            descriptor,
            receiver,
            receipt,
            record_id,
            entity_fingerprint,
        })
    }

    pub(crate) fn reference(&self) -> &UserDataResultReference {
        &self.prepared.reference
    }
    pub(crate) fn prepared(&self) -> &CapturedUserDataDownload {
        &self.prepared
    }
    pub(crate) fn descriptor(&self) -> &UnifiedTransferDescriptor {
        &self.descriptor
    }
    pub(crate) fn receiver(&self) -> &TransferReceiverIntent {
        &self.receiver
    }
    pub(crate) fn receipt(&self) -> &TransferCommitReceipt {
        &self.receipt
    }
    pub(crate) fn record_id(&self) -> &str {
        &self.record_id
    }
    pub(crate) fn entity_fingerprint(&self) -> &str {
        &self.entity_fingerprint
    }

    /// Native completion reads use the original captured source/session, even
    /// when its view has retired. A reopened view cannot rebind this result.
    pub(crate) fn check_read(
        &self,
        result_ref: &str,
        offset: u32,
        max_bytes: u32,
    ) -> Result<u32, ClientError> {
        self.prepared.call.check_after_dispatch()?;
        self.plan_read(result_ref, offset, max_bytes)
    }

    pub(super) fn plan_read(
        &self,
        result_ref: &str,
        offset: u32,
        max_bytes: u32,
    ) -> Result<u32, ClientError> {
        if result_ref != self.reference().result_ref
            || max_bytes == 0
            || max_bytes as usize > USER_DATA_BRIDGE_BYTES
            || offset > self.reference().size_bytes
        {
            return Err("component.user_data_result_invalid".into());
        }
        Ok((self.reference().size_bytes - offset).min(max_bytes))
    }

    /// `bytes` must come from original CompletedBody::read_range/inspect with
    /// this exact record, receipt, entity, purpose and prepared source tuple.
    /// Empty Ready bodies still require CompletedBody::inspect before here.
    pub(crate) fn completed_chunk(
        &self,
        result_ref: &str,
        offset: u32,
        max_bytes: u32,
        bytes: Vec<u8>,
    ) -> Result<UserDataResultChunk, ClientError> {
        let length = self.plan_read(result_ref, offset, max_bytes)?;
        if bytes.len() != length as usize {
            return Err("transfer.integrity".into());
        }
        Ok(UserDataResultChunk {
            result_ref: self.reference().result_ref.clone(),
            offset,
            next_offset: offset + length,
            size_bytes: self.reference().size_bytes,
            sha256: self.reference().sha256.clone(),
            prepared_fingerprint: self.reference().prepared_fingerprint.clone(),
            bytes,
        })
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String, ClientError> {
    let bytes = serde_json::to_vec(&("yichen.component.user-data.completed.v1", value))
        .map_err(|_| "transfer.invalid_request")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
