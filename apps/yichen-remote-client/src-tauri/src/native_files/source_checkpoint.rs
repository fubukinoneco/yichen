//! Passive original-upload facts in the existing native private record owner.
//! No credentials, tickets, task state, queue or new filesystem authority.
use std::{collections::BTreeMap, sync::{Arc, atomic::{AtomicBool, Ordering}}};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{TransferActor, TransferCommitReceipt, TransferDirection, TransferEnqueueRequest, TransferManagementRequest,
    TransferResourceRequest, UnifiedTransferDescriptor, UnifiedTransferIdentity, VerifiedTransferChunk,
    WorkspaceTransferUploadRequest, canonical_transfer_identity};
use yichen_interconnect::client::ClientError;

use super::super::{journal::{Journal, RecordError, RecordStorage}, platform::{NativeError, NativeFiles,
    OperationLease, WorkerRecord}, source::SourceProof};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadOwner {
    pub server_id: String,
    pub source_id: String,
    pub actor: TransferActor,
    pub storage_owner: String,
}

impl UploadOwner {
    pub(crate) fn record_id(&self, operation: &str) -> Result<String, ClientError> {
        canonical_transfer_identity(&self.source_id, &self.actor, operation).map_err(|_| "transfer.invalid_request")?;
        if self.server_id.is_empty() || self.server_id.len() > 256 || self.storage_owner.is_empty()
            || self.storage_owner.len() > 256 || !matches!(&self.actor, TransferActor::ServerMember { .. }) {
            return Err("transfer.invalid_request".into());
        }
        let bytes = serde_json::to_vec(&("yichen.remote-client.upload-source.v1", self, operation))
            .map_err(|_| "transfer.invalid_request")?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UploadPreparation {
    pub schema_version: u32,
    pub platform: String,
    pub record_id: String,
    pub owner: UploadOwner,
    pub workspace_request: WorkspaceTransferUploadRequest,
    pub request: TransferEnqueueRequest,
    pub source: SourceProof,
    pub identity: UnifiedTransferIdentity,
}

impl UploadPreparation {
    pub(crate) fn new(owner: UploadOwner, workspace_request: WorkspaceTransferUploadRequest,
        request: TransferEnqueueRequest, source: SourceProof) -> Result<Self, ClientError> {
        let identity = canonical_transfer_identity(&owner.source_id, &owner.actor, &request.operation_id)
            .map_err(|_| "transfer.invalid_request")?;
        let prepared = Self { schema_version: 1, platform: std::env::consts::OS.into(),
            record_id: owner.record_id(&request.operation_id)?, owner, workspace_request, request, source, identity };
        prepared.validate().map_err(record_error)?;
        Ok(prepared)
    }

    fn validate(&self) -> Result<(), RecordError> {
        self.workspace_request.validate().map_err(|_| RecordError::Invalid)?;
        self.request.validate().map_err(|_| RecordError::Invalid)?;
        self.source.validate().map_err(|_| RecordError::Invalid)?;
        let TransferResourceRequest::FileUpload { parent_ref, name, overwrite: None, source, total_bytes } = &self.request.resource
            else { return Err(RecordError::Invalid); };
        if self.schema_version != 1 || self.platform != std::env::consts::OS
            || self.owner.record_id(&self.request.operation_id).map_err(|_| RecordError::Invalid)? != self.record_id
            || self.identity != canonical_transfer_identity(&self.owner.source_id, &self.owner.actor, &self.request.operation_id)
                .map_err(|_| RecordError::Invalid)?
            || self.workspace_request.workspace_id != self.owner.source_id
            || self.workspace_request.operation_id != self.request.operation_id
            || &self.workspace_request.parent_ref != parent_ref || &self.workspace_request.name != name
            || source != &self.source.object || *total_bytes != self.source.total_bytes {
            return Err(RecordError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "upload_source_event", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum UploadEvent {
    Prepared { preparation: UploadPreparation },
    EnqueueDispatched,
    Bound { descriptor: UnifiedTransferDescriptor, actor: TransferActor },
    Accepted { sequence: u64 },
    Verified { chunk: VerifiedTransferChunk },
    ContentDigest { sha256: String },
    FinishDispatched,
    Receipt { receipt: TransferCommitReceipt },
}

#[derive(Default)]
pub(crate) struct UploadFacts {
    pub preparation: Option<UploadPreparation>,
    pub dispatched: bool,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub accepted_sequence: Option<u64>,
    pub verified: BTreeMap<u64, VerifiedTransferChunk>,
    pub finish_sha256: Option<String>,
    pub finish_dispatched: bool,
    pub receipt: Option<TransferCommitReceipt>,
}

impl UploadFacts {
    pub(crate) fn original_action(&self) -> Result<TransferManagementRequest, ClientError> {
        let prepared = self.preparation.as_ref().ok_or("transfer.effect_uncertain")?;
        if self.dispatched {
            Ok(TransferManagementRequest::Query { identity: self.descriptor.as_ref()
                .map_or_else(|| prepared.identity.clone(), |descriptor| descriptor.identity.clone()) })
        } else { Ok(TransferManagementRequest::Enqueue { request: prepared.request.clone() }) }
    }
    fn validate(&self, event: &UploadEvent) -> Result<(), RecordError> {
        if let UploadEvent::Prepared { preparation } = event {
            if self.preparation.is_some() { return Err(RecordError::Invalid); }
            return preparation.validate();
        }
        let prepared = self.preparation.as_ref().ok_or(RecordError::Invalid)?;
        if self.receipt.is_some() { return Err(RecordError::Invalid); }
        match event {
            UploadEvent::Prepared { .. } => unreachable!(),
            UploadEvent::EnqueueDispatched => {
                if self.dispatched || self.descriptor.is_some() { return Err(RecordError::Invalid); }
            }
            UploadEvent::Bound { descriptor, actor } => {
                descriptor.validate().map_err(|_| RecordError::Invalid)?;
                yichen_transfer::validate_descriptor_limits(descriptor, Default::default()).map_err(|_| RecordError::Invalid)?;
                if !self.dispatched || self.descriptor.is_some() || actor != &prepared.owner.actor
                    || descriptor.identity != prepared.identity || descriptor.direction != TransferDirection::Upload
                    || descriptor.source != prepared.source.object || descriptor.total_bytes != prepared.source.total_bytes
                    || descriptor.chunk_bytes != prepared.request.chunk_bytes || descriptor.sink.domain != "system.local_file_manager"
                    || descriptor.expected_sha256.is_some() {
                    return Err(RecordError::Invalid);
                }
            }
            UploadEvent::Accepted { sequence } => {
                if self.descriptor.is_none() || *sequence == 0 || self.accepted_sequence.is_some() {
                    return Err(RecordError::Invalid);
                }
            }
            UploadEvent::Verified { chunk } => {
                let descriptor = self.descriptor.as_ref().ok_or(RecordError::Invalid)?;
                let expected = descriptor.total_bytes.saturating_sub(chunk.offset).min(u64::from(descriptor.chunk_bytes));
                if self.accepted_sequence.is_none() || self.finish_sha256.is_some() || !hex64(&chunk.sha256)
                    || chunk.offset >= descriptor.total_bytes || chunk.offset % u64::from(descriptor.chunk_bytes) != 0
                    || u64::from(chunk.length) != expected || self.verified.contains_key(&chunk.offset)
                    || self.verified.len() >= yichen_transfer::core::CoreLimits::default().max_chunks as usize {
                    return Err(RecordError::Invalid);
                }
            }
            UploadEvent::ContentDigest { sha256 } => {
                let descriptor = self.descriptor.as_ref().ok_or(RecordError::Invalid)?;
                if self.accepted_sequence.is_none() || self.finish_sha256.is_some() || !hex64(sha256)
                    || self.verified.values().map(|chunk| u64::from(chunk.length)).sum::<u64>() != descriptor.total_bytes {
                    return Err(RecordError::Invalid);
                }
            }
            UploadEvent::FinishDispatched => {
                if self.finish_sha256.is_none() || self.finish_dispatched { return Err(RecordError::Invalid); }
            }
            UploadEvent::Receipt { receipt } => {
                let descriptor = self.descriptor.as_ref().ok_or(RecordError::Invalid)?;
                receipt.validate().map_err(|_| RecordError::Invalid)?;
                if self.finish_sha256.as_deref() != Some(receipt.sha256.as_str()) || receipt.identity != descriptor.identity
                    || receipt.actor != prepared.owner.actor || receipt.object != descriptor.sink
                    || receipt.size_bytes != descriptor.total_bytes {
                    return Err(RecordError::Invalid);
                }
            }
        }
        Ok(())
    }

    fn apply(&mut self, event: UploadEvent) -> Result<(), RecordError> {
        self.validate(&event)?;
        match event {
            UploadEvent::Prepared { preparation } => self.preparation = Some(preparation),
            UploadEvent::EnqueueDispatched => self.dispatched = true,
            UploadEvent::Bound { descriptor, .. } => self.descriptor = Some(descriptor),
            UploadEvent::Accepted { sequence } => self.accepted_sequence = Some(sequence),
            UploadEvent::Verified { chunk } => { self.verified.insert(chunk.offset, chunk); },
            UploadEvent::ContentDigest { sha256 } => self.finish_sha256 = Some(sha256),
            UploadEvent::FinishDispatched => self.finish_dispatched = true,
            UploadEvent::Receipt { receipt } => self.receipt = Some(receipt),
        }
        Ok(())
    }
}

pub(crate) struct UploadRecord<S> { journal: Journal<S>, facts: UploadFacts }
impl<S: RecordStorage> UploadRecord<S> {
    pub(crate) fn create(storage: S, preparation: UploadPreparation) -> Result<Self, RecordError> {
        let mut record = Self { journal: Journal::create(storage)?, facts: UploadFacts::default() };
        record.append(UploadEvent::Prepared { preparation })?;
        Ok(record)
    }
    pub(crate) fn recover(storage: S, owner: &UploadOwner, request: &WorkspaceTransferUploadRequest) -> Result<Self, RecordError> {
        let record = Self::inspect(storage)?;
        if record.facts.preparation.as_ref().is_none_or(|prepared|
            &prepared.owner != owner || &prepared.workspace_request != request) {
            return Err(RecordError::Quarantined);
        }
        Ok(record)
    }
    pub(in crate::native_files) fn inspect(storage: S) -> Result<Self, RecordError> {
        let mut facts = UploadFacts::default();
        let journal = Journal::recover(storage, |event| facts.apply(event))?;
        if facts.preparation.is_none() { return Err(RecordError::Quarantined); }
        Ok(Self { journal, facts })
    }
    pub(crate) fn facts(&self) -> &UploadFacts { &self.facts }
    pub(crate) fn append(&mut self, event: UploadEvent) -> Result<(), RecordError> {
        self.facts.validate(&event)?;
        self.journal.append(&event)?;
        self.facts.apply(event)
    }
    #[cfg(test)]
    fn into_storage(self) -> S { self.journal.into_storage() }
}

pub(crate) struct NativeUploadCheckpoint {
    record: UploadRecord<WorkerRecord>,
    operation: Arc<OperationLease>,
    executing: Arc<AtomicBool>,
}

/// The original operation remains excluded while an actual binary tail is
/// owned by NativeOwner, even after the request's held-source lock returns.
pub(crate) struct UploadExecutionLease {
    executing: Arc<AtomicBool>,
    _operation: Arc<OperationLease>,
}
impl Drop for UploadExecutionLease {
    fn drop(&mut self) { self.executing.store(false, Ordering::Release); }
}

impl NativeUploadCheckpoint {
    pub(crate) fn open(native: &NativeFiles, owner: &UploadOwner, request: &WorkspaceTransferUploadRequest)
        -> Result<Option<Self>, ClientError> {
        let id = owner.record_id(&request.operation_id)?;
        let operation = native.admit_operation(&id).map_err(native_error)?;
        let storage = match native.upload_source_record(&id, false) {
            Ok(storage) => storage,
            Err(NativeError::NotFound) => return Ok(None),
            Err(error) => return Err(native_error(error)),
        };
        Ok(Some(Self { record: UploadRecord::recover(storage, owner, request).map_err(record_error)?,
            operation: Arc::new(operation), executing: Arc::default() }))
    }
    pub(crate) fn create(native: &NativeFiles, preparation: UploadPreparation) -> Result<Self, ClientError> {
        let operation = native.admit_operation(&preparation.record_id).map_err(native_error)?;
        let storage = native.upload_source_record(&preparation.record_id, true).map_err(native_error)?;
        Ok(Self { record: UploadRecord::create(storage, preparation).map_err(record_error)?,
            operation: Arc::new(operation), executing: Arc::default() })
    }
    pub(crate) fn facts(&self) -> &UploadFacts { self.record.facts() }
    pub(crate) fn append(&mut self, event: UploadEvent) -> Result<(), ClientError> {
        self.record.append(event).map_err(record_error)
    }
    pub(in crate::native_files) fn begin_execution(&self) -> Result<UploadExecutionLease, ClientError> {
        self.executing.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "remote.control_busy")?;
        Ok(UploadExecutionLease { executing: self.executing.clone(), _operation: self.operation.clone() })
    }
}

fn hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn record_error(error: RecordError) -> ClientError {
    match error { RecordError::Limited => "transfer.limited", RecordError::Invalid => "transfer.conflict",
        RecordError::Unavailable | RecordError::Quarantined => "transfer.effect_uncertain" }.into()
}
fn native_error(error: NativeError) -> ClientError {
    match error { NativeError::Conflict => "remote.control_busy", NativeError::LimitExceeded => "transfer.limited",
        NativeError::VersionConflict | NativeError::UnsafeObject => "transfer.effect_uncertain",
        _ => "transfer.storage_unavailable" }.into()
}

#[cfg(test)]
#[path = "source_checkpoint_tests.rs"]
mod tests;
