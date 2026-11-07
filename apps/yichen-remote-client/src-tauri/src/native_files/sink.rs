use std::{cell::Cell, ffi::OsStr, sync::Arc};

use sha2::{Digest, Sha256};
use yichen_contracts::{AuthenticatedTransferContext, TransferCommitReceipt, TransferCommitStatus,
    TransferManagementResponse, TransferReceiverCommitAcceptance, UnifiedTransferDescriptor, VerifiedTransferChunk};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    TransferSession, TransferSink, TransferSource};

use super::{journal::RecordError, maintenance::MaintenanceRecovery, record::ReceiverRecord, recovery::Event,
    platform::{NativeError, ObjectSnapshot, OperationLease, RemoteDirectory, RemoteFile, WorkerRecord, entity, require_cold_entity}};

pub(super) struct HeldReceiver {
    pub(super) record: ReceiverRecord<WorkerRecord>,
    pub(super) parent: RemoteDirectory,
    stage: Option<RemoteFile>,
    pub(super) context: AuthenticatedTransferContext,
    pub(super) guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    pub(super) io_unknown: bool,
    pub(super) _operation: OperationLease,
    pub(super) maintenance: MaintenanceRecovery<WorkerRecord>,
    sealed: Option<SealedStageProof>,
    sealed_live: Cell<bool>,
    #[cfg(test)]
    full_body_passes: usize,
}

// This is deliberately neither serializable nor transferable to a reopened cap.
// Only the same receiver can create it after core readback and durable intent.
struct SealedStageProof {
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    operation_id: String,
    snapshot: ObjectSnapshot,
    sha256: String,
}

impl HeldReceiver {
    #[cfg(windows)]
    pub(super) fn reserve_receive_capacity(&self, descriptor: &UnifiedTransferDescriptor,
        bulk: &super::platform::BulkPermit, remaining: u64) -> Result<(), yichen_interconnect::client::ClientError> {
        use super::{download_driver::core_error, receiver_capacity::ReceiverVolumeKey};
        self.binding(descriptor, &self.context).map_err(core_error)?;
        self.authorize(&self.context, descriptor, AuthorizationPoint::WriteStaging, self.guard.as_ref()).map_err(core_error)?;
        if remaining == 0 { return Ok(()); }
        let observation = bulk.capacity_observation().map_err(|error|
            yichen_interconnect::client::ClientError::Local(error.code()))?;
        // Only a held original cap crosses the read lane. No bulk/core lock or
        // renderer-selected path survives across the native observation.
        let space = self.parent.available_to_caller_space().map_err(|_|
            yichen_interconnect::client::ClientError::Local("transfer.storage_unavailable"))?;
        let parent = &self.record.facts().preparation.as_ref().ok_or("transfer.invalid_state")?.selection.parent;
        if space.directory.identity.id128_parts() != Some((parent.volume, parent.id))
            || space.directory.creation_time != parent.birth || space.volume_serial != parent.volume {
            return Err("transfer.conflict".into());
        }
        let volume = match space.namespace {
            yichen_file_native::WindowsCapacityNamespace::LocalVolume { namespace_utf16 } =>
                ReceiverVolumeKey::WindowsLocal { volume_namespace_utf16: namespace_utf16, serial: space.volume_serial },
            yichen_file_native::WindowsCapacityNamespace::NetworkShare { source_utf16 } =>
                ReceiverVolumeKey::WindowsNetwork { share_source_utf16: source_utf16, serial: space.volume_serial },
        };
        let available = space.available_to_caller;
        #[cfg(feature = "owned-consumer-fixture")]
        let available = bulk.clamp_observed_capacity_for_fixture(
            &self.record.facts().preparation.as_ref().ok_or("transfer.invalid_state")?.operation_id, available);
        bulk.reserve_capacity(observation, volume, available, remaining)
            .map_err(|error| yichen_interconnect::client::ClientError::Local(error.code()))
    }

    /// Only the original confirmed FileDownload cap can become a media reader.
    /// This leaves commit, unknown-effect recovery and publication security unchanged.
    pub(super) fn into_live_media_reader(mut self)
        -> Result<Option<super::media_port::NativeMediaReader>, CoreError> {
        let facts = self.record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if !facts.confirmed || !matches!(prepared.purpose, super::recovery::DestinationPurpose::PrivateMediaResult { .. })
            || self.io_unknown { return Err(CoreError::InvalidState); }
        let descriptor = facts.descriptor.as_ref().ok_or(CoreError::InvalidState)?;
        self.authorize(&self.context, descriptor, AuthorizationPoint::RecoverReceipt, self.guard.as_ref())?;
        let Some(file) = self.stage.take() else { return Ok(None); };
        super::media_port::NativeMediaReader::from_confirmed(self.record, self.parent, file, self._operation).map(Some)
    }

    /// Preserve the same completed fd for the original ToolIntent's readonly
    /// result lifecycle. A cold reconstruction never mints this live proof.
    pub(super) fn into_live_userdata_reader(mut self)
        -> Result<Option<super::completed::NativeUserDataReader>, CoreError> {
        let facts = self.record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if !facts.confirmed || !matches!(prepared.purpose, super::recovery::DestinationPurpose::PrivateUserDataResult { .. })
            || self.io_unknown { return Err(CoreError::InvalidState); }
        let descriptor = facts.descriptor.as_ref().ok_or(CoreError::InvalidState)?;
        self.authorize(&self.context, descriptor, AuthorizationPoint::RecoverReceipt, self.guard.as_ref())?;
        let Some(file) = self.stage.take() else { return Ok(None); };
        super::completed::NativeUserDataReader::from_confirmed(self.record, self.parent, file, self._operation).map(Some)
    }

    pub(super) fn new(record: ReceiverRecord<WorkerRecord>, parent: RemoteDirectory,
        stage: Option<RemoteFile>, context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>, operation: OperationLease,
        maintenance: MaintenanceRecovery<WorkerRecord>) -> Self {
        Self { record, parent, stage, context, guard, io_unknown: false, _operation: operation,
            maintenance, sealed: None, sealed_live: Cell::new(false),
            #[cfg(test)] full_body_passes: 0 }
    }

    fn invalidate_proof(&self) { self.sealed_live.set(false); }

    pub(super) fn observe_automatic_resume_failure(&mut self, session_sha256: String) -> Result<(), CoreError> {
        let MaintenanceRecovery::Known(state) = &mut self.maintenance else { return Err(CoreError::EffectUncertain); };
        if state.state().auto_resume_failed_session_sha256.as_ref() == Some(&session_sha256) { return Ok(()); }
        let mut next = state.state().clone(); next.auto_resume_failed_session_sha256 = Some(session_sha256);
        // self retains the original operation lease across the failure write;
        // another recovery cannot slip in before this attempt is suppressed.
        state.store(next).map_err(record_error)
    }

    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint, guard: &dyn AuthorizationGuard) -> Result<(), CoreError> {
        let result = guard.authorize(context, descriptor, point);
        if result.is_err() { self.invalidate_proof(); }
        result
    }

    /// Seal the original private writable cap, not a caller-provided digest.
    /// No owner/store lock is retained across the original core byte readback.
    pub(super) fn verify_received_and_reserve(&mut self, transfer: &mut TransferSession,
        now: u64, source: &dyn TransferSource) -> Result<String, CoreError> {
        self.invalidate_proof();
        self.sealed = None;
        let descriptor = transfer.descriptor().clone();
        let guard = self.guard.clone();
        self.binding(&descriptor, &self.context)?;
        self.authorize(&self.context, &descriptor, AuthorizationPoint::Verify, guard.as_ref())?;
        let prepared = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        let staging_id = prepared.receiver.preparation_id.clone();
        let operation_id = prepared.operation_id.clone();
        let before = self.staging(&descriptor, &staging_id)?;
        if before.length != descriptor.total_bytes { return Err(CoreError::Integrity); }
        #[cfg(test)] { self.full_body_passes += 1; }
        let sha256 = transfer.verify_received(now, guard.as_ref(), source, self)?;
        self.authorize(&self.context, &descriptor, AuthorizationPoint::Verify, guard.as_ref())?;
        if self.staging(&descriptor, &staging_id)? != before { return Err(CoreError::Conflict); }
        if let Some(original) = &self.record.facts().commit_sha256 {
            if original != &sha256 { return Err(CoreError::Integrity); }
        } else {
            self.io_unknown = true;
            self.record.append(Event::CommitIntent { sha256: sha256.clone() }).map_err(record_error)?;
            self.io_unknown = false;
        }
        self.sealed = Some(SealedStageProof { descriptor, context: self.context.clone(),
            operation_id, snapshot: before, sha256: sha256.clone() });
        self.sealed_live.set(true);
        Ok(sha256)
    }

    #[cfg(test)]
    pub(super) fn has_stage(&self) -> bool { self.stage.is_some() }

    #[cfg(test)]
    pub(super) fn full_body_passes(&self) -> usize { self.full_body_passes }

    #[cfg(test)]
    pub(super) fn fault_rename_without_receipt(&mut self) -> Result<(), CoreError> {
        self.invalidate_proof();
        let name = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?
            .selection.file_name.clone();
        let snapshot = self.stage.as_ref().ok_or(CoreError::InvalidState)?.snapshot().map_err(native_error)?;
        self.dispatch_stage(&name, snapshot)
    }

    #[cfg(all(test, windows))]
    fn fault_rename_without_publication_security(&mut self) -> Result<(), CoreError> {
        self.invalidate_proof();
        let name = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?
            .selection.file_name.clone();
        self.record.append(Event::PublicationSecurityRequired).map_err(record_error)?;
        self.record.append(Event::Dispatch).map_err(record_error)?;
        self.io_unknown = true;
        let stage = self.stage.as_ref().ok_or(CoreError::InvalidState)?;
        stage.rename_to(&self.parent, &name).map_err(native_error)?;
        stage.sync().map_err(native_error)
    }

    fn dispatch_stage(&mut self, name: &str, snapshot: ObjectSnapshot) -> Result<(), CoreError> {
        #[cfg(windows)]
        let public = matches!(self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?.purpose,
            super::recovery::DestinationPurpose::UserSelected);
        #[cfg(windows)]
        if public && !self.record.facts().publication_security_required {
            self.record.append(Event::PublicationSecurityRequired).map_err(record_error)?;
        }
        self.record.append(Event::Dispatch).map_err(record_error)?;
        self.io_unknown = true;
        #[cfg(windows)]
        if public {
            return (|| {
                let stage = self.stage.as_ref().ok_or(CoreError::InvalidState)?;
                let published = stage.publish_new_file(&self.parent, name, snapshot).map_err(native_error)?;
                self.record.append(Event::PublicationSecurityApplied {
                    entity: entity(published.snapshot).map_err(native_error)?,
                    parent: entity(self.parent.snapshot().map_err(native_error)?).map_err(native_error)?,
                    dacl_sha256: published.dacl_sha256, parent_dacl_sha256: published.parent_dacl_sha256,
                }).map_err(record_error)?;
                Ok::<(), CoreError>(())
            })().map_err(|_| CoreError::EffectUncertain);
        }
        #[cfg(not(windows))]
        let _ = snapshot;
        let stage = self.stage.as_ref().ok_or(CoreError::InvalidState)?;
        stage.rename_to(&self.parent, name).map_err(native_error)?;
        stage.sync().map_err(native_error)
    }

    fn require_publication_security_complete(&self) -> Result<(), CoreError> {
        let facts = self.record.facts();
        let required = facts.publication_security_required;
        #[cfg(windows)]
        let required = required || matches!(facts.preparation.as_ref().ok_or(CoreError::InvalidState)?.purpose,
            super::recovery::DestinationPurpose::UserSelected);
        if required && !facts.publication_security_applied { return Err(CoreError::EffectUncertain); }
        Ok(())
    }

    pub(super) fn observe_connection(&mut self, connected: bool, now: u64, explicit_resume: bool) -> Result<(), CoreError> {
        let MaintenanceRecovery::Known(file) = &mut self.maintenance else { return Ok(()); };
        let mut state = file.state().clone();
        if explicit_resume { state.paused = false; state.auto_resume_failed_session_sha256 = None; }
        if connected { state.disconnected_since = None; }
        else if !state.paused && state.disconnected_since.is_none() { state.disconnected_since = Some(now); }
        if let Err(error) = file.store(state) {
            self.maintenance = MaintenanceRecovery::ExplicitResumeRequired;
            return Err(record_error(error));
        }
        Ok(())
    }

    /// Consuming the receiver drops the original writable stage capability.
    /// This returns only a locator; cache reads must reopen CompletedBody and
    /// recheck current native owner, authorization and physical entity.
    pub(super) fn into_confirmed_cache_locator(self) -> Result<(String, TransferCommitReceipt, String), CoreError> {
        let facts = self.record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if !facts.confirmed || !matches!(prepared.purpose, super::recovery::DestinationPurpose::PrivateAppearanceCache { .. }) {
            return Err(CoreError::InvalidState);
        }
        Ok((prepared.record_id.clone(), facts.receipt.clone().ok_or(CoreError::InvalidState)?,
            prepared.selection.staging.fingerprint().map_err(record_error)?))
    }

    pub(super) fn record_host_confirmation(&mut self, response: &TransferManagementResponse) -> Result<(), CoreError> {
        self.record.facts().confirm_response(response).map_err(|_| CoreError::EffectUncertain)?;
        if self.record.facts().confirmed { return Ok(()); }
        self.record.append(Event::HostConfirmed).map_err(record_error)
    }

    fn binding(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<(), CoreError> {
        let facts = self.record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if facts.descriptor.as_ref() != Some(descriptor) || context != &self.context
            || context.source_id != prepared.source_id || context.actor != prepared.actor || self.io_unknown {
            self.invalidate_proof();
            return Err(CoreError::Conflict);
        }
        if entity(self.parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent {
            self.invalidate_proof();
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    fn staging(&self, descriptor: &UnifiedTransferDescriptor, staging_id: &str) -> Result<ObjectSnapshot, CoreError> {
        self.binding(descriptor, &self.context)?;
        let prepared = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if prepared.receiver.preparation_id != staging_id || self.record.facts().dispatched
            || self.record.facts().retirement_dispatched { return Err(CoreError::InvalidState); }
        let snapshot = self.stage.as_ref().ok_or(CoreError::InvalidState)?.snapshot().map_err(|error| {
            self.invalidate_proof(); native_error(error)
        })?;
        if snapshot.directory || snapshot.length > descriptor.total_bytes
            || entity(snapshot).map_err(native_error)? != prepared.selection.staging {
            self.invalidate_proof();
            return Err(CoreError::Conflict);
        }
        Ok(snapshot)
    }

    pub(super) fn reserve_commit(&mut self, descriptor: &UnifiedTransferDescriptor, sha256: &str) -> Result<(), CoreError> {
        self.invalidate_proof();
        self.sealed = None;
        self.binding(descriptor, &self.context)?;
        self.authorize(&self.context, descriptor, AuthorizationPoint::Verify, self.guard.as_ref())?;
        let prepared = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        let snapshot = self.staging(descriptor, &prepared.receiver.preparation_id)?;
        if snapshot.length != descriptor.total_bytes { return Err(CoreError::Integrity); }
        #[cfg(test)] { self.full_body_passes += 1; }
        let actual = hash_file(self.stage.as_mut().ok_or(CoreError::InvalidState)?, snapshot)?;
        if actual != sha256 { return Err(CoreError::Integrity); }
        if self.record.facts().commit_sha256.as_deref() == Some(sha256) { return Ok(()); }
        self.record.append(Event::CommitIntent { sha256: sha256.into() }).map_err(record_error)
    }

    /// Only a previously validated current pinned control response may call
    /// this method. The acceptance JSON is not independently signed authority.
    pub(super) fn record_acceptance(&mut self, acceptance: TransferReceiverCommitAcceptance) -> Result<(), CoreError> {
        if self.record.facts().acceptance.as_ref() == Some(&acceptance) { return Ok(()); }
        self.record.append(Event::Accepted { acceptance }).map_err(record_error)
    }

    fn read(&mut self, descriptor: &UnifiedTransferDescriptor, staging_id: &str, offset: u64,
        length: u32, point: AuthorizationPoint) -> Result<Vec<u8>, CoreError> {
        self.authorize(&self.context, descriptor, point, self.guard.as_ref())?;
        let snapshot = self.staging(descriptor, staging_id)?;
        let result = self.stage.as_mut().ok_or(CoreError::InvalidState)?.read_range(snapshot, offset, length).map_err(native_error);
        if result.is_err() { self.invalidate_proof(); }
        result
    }

    fn receipt_from_original_target(&mut self, descriptor: &UnifiedTransferDescriptor) -> Result<Option<TransferCommitReceipt>, CoreError> {
        if let Some(receipt) = &self.record.facts().receipt { return Ok(Some(receipt.clone())); }
        let facts = self.record.facts();
        if !facts.dispatched { return Ok(None); }
        // Even an old unreceipted Windows public dispatch lacks permission
        // completion proof. Existing durable legacy receipts returned above
        // retain their validity; never repair an unknown effect by byte equality.
        self.require_publication_security_complete()?;
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if self.stage.is_none() {
            require_cold_entity(&prepared.selection.staging).map_err(native_error)?;
        }
        let mut file = match self.parent.open_file(OsStr::new(&prepared.selection.file_name), false) {
            Ok(file) => file,
            Err(NativeError::NotFound) => return Ok(None),
            Err(error) => return Err(native_error(error)),
        };
        let snapshot = file.snapshot().map_err(native_error)?;
        if snapshot.directory || snapshot.length != descriptor.total_bytes
            || entity(snapshot).map_err(native_error)? != prepared.selection.staging { return Err(CoreError::Conflict); }
        #[cfg(test)] { self.full_body_passes += 1; }
        let digest = hash_file(&mut file, snapshot)?;
        if facts.commit_sha256.as_ref() != Some(&digest) { return Err(CoreError::Integrity); }
        self.persist_receipt(descriptor, snapshot, digest).map(Some)
    }

    fn persist_receipt(&mut self, descriptor: &UnifiedTransferDescriptor, snapshot: ObjectSnapshot,
        digest: String) -> Result<TransferCommitReceipt, CoreError> {
        self.require_publication_security_complete()?;
        let prepared = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if snapshot.directory || snapshot.length != descriptor.total_bytes
            || entity(snapshot).map_err(native_error)? != prepared.selection.staging
            || self.record.facts().commit_sha256.as_ref() != Some(&digest) { return Err(CoreError::Integrity); }
        let mut object = descriptor.sink.clone();
        object.version = snapshot_revision(snapshot)?;
        let receipt = TransferCommitReceipt { identity: descriptor.identity.clone(), status: TransferCommitStatus::Committed,
            object, storage_owner: prepared.receiver.storage_owner.clone(), actor: prepared.actor.clone(),
            size_bytes: descriptor.total_bytes, sha256: digest, receipt_id: prepared.operation_id.clone() };
        receipt.validate().map_err(|_| CoreError::InvalidContract)?;
        self.record.append(Event::Receipt { receipt: receipt.clone(), entity: entity(snapshot).map_err(native_error)? })
            .map_err(record_error)?;
        Ok(receipt)
    }
}

pub(super) fn snapshot_revision(snapshot: ObjectSnapshot) -> Result<String, CoreError> {
    let revision = serde_json::to_vec(&(entity(snapshot).map_err(native_error)?, snapshot.length,
        snapshot.last_write_time, snapshot.change_time, snapshot.attributes)).map_err(|_| CoreError::StorageUnavailable)?;
    Ok(hex(&Sha256::digest(revision)))
}

impl TransferSink for HeldReceiver {
    fn expected_storage_owner(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext) -> Result<String, CoreError> {
        self.binding(descriptor, context)?;
        Ok(self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?.receiver.storage_owner.clone())
    }

    fn write_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging_id: &str, offset: u64, bytes: &[u8]) -> Result<(), CoreError> {
        self.invalidate_proof();
        self.sealed = None;
        self.authorize(&self.context, descriptor, AuthorizationPoint::WriteStaging, self.guard.as_ref())?;
        self.staging(descriptor, staging_id)?;
        if self.record.facts().commit_sha256.is_some() || descriptor.chunk_length(offset).ok() != u32::try_from(bytes.len()).ok() {
            return Err(CoreError::InvalidState);
        }
        let digest = hex(&Sha256::digest(bytes));
        if let Some(verified) = self.record.facts().chunks.get(&offset) {
            return if verified.length as usize == bytes.len() && verified.sha256 == digest { Ok(()) } else { Err(CoreError::Integrity) };
        }
        self.io_unknown = true;
        self.stage.as_mut().ok_or(CoreError::InvalidState)?.write_range(offset, bytes).map_err(native_error)?;
        self.record.append(Event::Verified { chunk: VerifiedTransferChunk { offset,
            length: u32::try_from(bytes.len()).map_err(|_| CoreError::LimitExceeded)?, sha256: digest } }).map_err(record_error)?;
        self.io_unknown = false;
        Ok(())
    }

    fn read_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging_id: &str, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.read(descriptor, staging_id, offset, length, AuthorizationPoint::Verify)
    }

    fn read_resume_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging_id: &str, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.read(descriptor, staging_id, offset, length, AuthorizationPoint::Resume)
    }

    fn qualify_resume(&self, descriptor: &UnifiedTransferDescriptor, staging_id: &str, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        self.binding(descriptor, context)?;
        self.authorize(context, descriptor, AuthorizationPoint::Resume, self.guard.as_ref())?;
        self.staging(descriptor, staging_id).map(|_| ())
    }

    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging_id: &str, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        self.binding(descriptor, context)?;
        self.authorize(context, descriptor, AuthorizationPoint::WriteStaging, self.guard.as_ref())?;
        self.staging(descriptor, staging_id).map(|_| ())
    }

    fn commit(&mut self, request: CommitRequest<'_>, context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard) -> Result<TransferCommitReceipt, CoreError> {
        let proof = self.sealed.take().filter(|_| self.sealed_live.replace(false));
        self.binding(request.descriptor, context)?;
        self.authorize(context, request.descriptor, AuthorizationPoint::Commit, guard)?;
        let facts = self.record.facts();
        if facts.acceptance.is_none() || facts.commit_sha256.as_deref() != Some(request.sha256) {
            return Err(CoreError::InvalidState);
        }
        if facts.dispatched {
            return self.receipt_from_original_target(request.descriptor)?.ok_or(CoreError::EffectUncertain);
        }
        let snapshot = self.staging(request.descriptor, request.staging_id)?;
        if snapshot.length != request.descriptor.total_bytes { return Err(CoreError::Integrity); }
        let operation_id = &self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?.operation_id;
        let proved = proof.is_some_and(|proof| proof.descriptor == *request.descriptor && proof.context == *context
            && proof.operation_id == *operation_id && proof.snapshot == snapshot && proof.sha256 == request.sha256);
        if !proved {
            // A cold accepted recovery or expired cap proof keeps its complete readback.
            #[cfg(test)] { self.full_body_passes += 1; }
            if hash_file(self.stage.as_mut().ok_or(CoreError::InvalidState)?, snapshot)? != request.sha256 {
                return Err(CoreError::Integrity);
            }
        }
        self.authorize(context, request.descriptor, AuthorizationPoint::Commit, guard)?;
        let name = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?.selection.file_name.clone();
        self.dispatch_stage(&name, snapshot)?;
        let file = self.stage.as_mut().ok_or(CoreError::InvalidState)?;
        let final_snapshot = file.snapshot().map_err(native_error)?;
        #[cfg(test)] { self.full_body_passes += 1; }
        let digest = hash_file(file, final_snapshot)?;
        let receipt = self.persist_receipt(request.descriptor, final_snapshot, digest)?;
        self.io_unknown = false;
        Ok(receipt)
    }

    fn lookup_receipt(&mut self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.binding(descriptor, context)?;
        self.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt, self.guard.as_ref())?;
        self.receipt_from_original_target(descriptor)
    }
}

fn hash_file(file: &mut RemoteFile, snapshot: ObjectSnapshot) -> Result<String, CoreError> {
    let mut digest = Sha256::new();
    let mut offset = 0;
    while offset < snapshot.length {
        let length = (snapshot.length - offset).min(1_048_576) as u32;
        let bytes = file.read_range(snapshot, offset, length).map_err(native_error)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        digest.update(&bytes); offset += u64::from(length);
    }
    if file.snapshot().map_err(native_error)? != snapshot { return Err(CoreError::Conflict); }
    Ok(hex(&digest.finalize()))
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() }
fn record_error(error: RecordError) -> CoreError {
    match error { RecordError::Limited => CoreError::LimitExceeded, RecordError::Invalid => CoreError::InvalidContract,
        RecordError::Quarantined | RecordError::Unavailable => CoreError::EffectUncertain }
}
fn native_error(error: NativeError) -> CoreError {
    match error { NativeError::Conflict | NativeError::VersionConflict => CoreError::Conflict,
        NativeError::LimitExceeded => CoreError::LimitExceeded, NativeError::EffectUncertain => CoreError::EffectUncertain,
        _ => CoreError::StorageUnavailable }
}

#[cfg(all(test, windows))]
#[path = "publication_security_native_tests.rs"]
mod publication_security_native_tests;

#[cfg(all(test, windows))]
mod sealed_proof_tests {
    use super::*;
    use std::path::PathBuf;
    use yichen_contracts::{TransferActor, TransferChecksumAlgorithm, TransferDirection, TransferReceivedStreamClaims,
        TransferResumeState, UnifiedTransferIdentity, UnifiedTransferState};
    use super::super::{native_tests::WorkerStop, preparation::{ReceiverRequest, prepare}, source::HeldSource};

    struct Guard { descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext }
    impl AuthorizationGuard for Guard {
        fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
            _: AuthorizationPoint) -> Result<(), CoreError> {
            if context == &self.context && descriptor == &self.descriptor { Ok(()) } else { Err(CoreError::Revoked) }
        }
    }

    /// Real held normal-6 bytes; acceptance is synthetic. This is not a Host,
    /// TLS, disk-throughput or SMB benchmark and is only run in the sole slot.
    #[test]
    #[ignore = "requires the explicitly prepared production worker and serialized native slot"]
    fn owned_native_same_cap_proof_keeps_two_passes_and_cold_or_expired_proofs_recheck() {
        let executable = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("explicit production worker"));
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let root = workspace.join(".validation").join(format!("thin-sealed-proof-{}",
            yichen_interconnect::client::random_hex::<16>().unwrap()));
        std::fs::create_dir_all(root.join("output")).unwrap();
        let root = root.canonicalize().unwrap();
        assert!(root.starts_with(workspace.join(".validation")));
        let bytes: Vec<_> = (0..1_048_699usize).map(|index| (index % 251) as u8).collect();
        let source_path = root.join("source.bin");
        std::fs::write(&source_path, &bytes).unwrap();
        let (stop, native) = WorkerStop::start(&root, &executable, "same_cap_seal_matrix");
        let source = HeldSource::open(&native, &source_path, &"c".repeat(64)).unwrap();
        let source_snapshot = source.describe().unwrap();
        let actor = TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() };
        let sha256 = yichen_transfer::integrity::sha256(&bytes);
        for chunk_bytes in [65_536, 1_048_576] {
            for mode in ["live", "cold", "invalidated", "changed"] {
                let operation = format!("sealed-{chunk_bytes}-{mode}");
                let destination = root.join("output").join(format!("{operation}.bin"));
                let request = || ReceiverRequest { source_id: "fixture-source", actor: &actor, storage_owner: "fixture-native-owner",
                    operation_id: &operation, source: Some(&source_snapshot.object), published_source: None,
                    total_bytes: Some(bytes.len() as u64), expected_sha256: Some(&sha256) };
                let mut prepared = prepare(&native, request(), &destination).unwrap();
                let original = prepared.preparation().clone();
                prepared.enqueue_intent(yichen_contracts::TransferEnqueueRequest { operation_id: operation.clone(), chunk_bytes,
                    resource: yichen_contracts::TransferResourceRequest::FileDownload { entry_ref: original.source.as_ref().unwrap().object_id.clone(),
                        expected_revision: original.source.as_ref().unwrap().version.clone(), receiver: original.receiver.clone() } }).unwrap();
                let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
                    source_id: "fixture-source".into(), transfer_id: operation.clone(), idempotency_key: operation.clone() },
                    direction: TransferDirection::Download, source: source_snapshot.object.clone(), sink: original.receiver.destination.clone(),
                    total_bytes: bytes.len() as u64, chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                    expected_sha256: Some(sha256.clone()) };
                let context = AuthenticatedTransferContext { source_id: "fixture-source".into(), actor: actor.clone(),
                    session_binding: "fixture-session".into(), connection_epoch: 1 };
                let guard = Arc::new(Guard { descriptor: descriptor.clone(), context: context.clone() });
                let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
                let mut session = TransferSession::restore(TransferResumeState { descriptor: descriptor.clone(), actor: actor.clone(),
                    staging_id: original.receiver.preparation_id.clone(), state: UnifiedTransferState::Admitted,
                    verified_chunks: vec![], verified_sha256: None, expires_at_unix_ms: 100_000 }, descriptor.clone(), context.clone(),
                    1, Default::default(), guard.as_ref(), &source, &mut sink).unwrap();
                for offset in (0..bytes.len()).step_by(chunk_bytes as usize) {
                    let chunk = &bytes[offset..(offset + chunk_bytes as usize).min(bytes.len())];
                    session.receive_chunk(&descriptor.source.version, offset as u64, chunk,
                        &yichen_transfer::integrity::sha256(chunk), 1, guard.as_ref(), &mut sink).unwrap();
                }
                assert_eq!(sink.verify_received_and_reserve(&mut session, 1, &source).unwrap(), sha256);
                assert_eq!(sink.full_body_passes(), 1);
                sink.record_acceptance(TransferReceiverCommitAcceptance { claims: TransferReceivedStreamClaims {
                    protocol_version: 1, descriptor: descriptor.clone(), context: context.clone(), ticket_id: "fixture-ticket".into(),
                    receiver: original.receiver.clone(), sha256: sha256.clone() }, accepted_revision: 2, accepted_at_unix_ms: 1 }).unwrap();
                if mode == "cold" {
                    drop(session); drop(sink);
                    sink = prepare(&native, request(), &destination).unwrap().bind(descriptor.clone(), context.clone(), guard.clone()).unwrap();
                    assert!(!sink.sealed_live.get());
                    assert_eq!(sink.full_body_passes(), 0);
                } else if mode == "invalidated" {
                    assert_eq!(sink.write_chunk(&descriptor, &original.receiver.preparation_id, 0,
                        &bytes[..chunk_bytes as usize]), Err(CoreError::InvalidState));
                    assert!(!sink.sealed_live.get(), "even a refused write possibility invalidates the local proof");
                } else if mode == "changed" {
                    sink.invalidate_proof();
                    sink.stage.as_mut().unwrap().write_range(0, &[255]).unwrap();
                }
                let result = sink.commit(CommitRequest { descriptor: &descriptor,
                    staging_id: &original.receiver.preparation_id, sha256: &sha256 }, &context, guard.as_ref());
                if mode == "changed" {
                    assert_eq!(result, Err(CoreError::Integrity));
                    assert!(!sink.record.facts().dispatched);
                    assert!(!destination.exists());
                    assert_eq!(sink.full_body_passes(), 2);
                } else {
                    assert_eq!(result.unwrap().sha256, sha256);
                    let expected = if mode == "invalidated" { 3 } else { 2 };
                    assert_eq!(sink.full_body_passes(), expected);
                    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
                }
                eprintln!("sealed proof chunk_bytes={chunk_bytes} mode={mode} sink_complete_body_passes={}", sink.full_body_passes());
                drop(sink);
            }
        }
        drop(source); drop(native); stop.finish();
        eprintln!("owned sealed proof fixture retained at {}", root.display());
    }
}
