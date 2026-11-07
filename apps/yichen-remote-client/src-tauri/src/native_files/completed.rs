//! Host-confirmed private cache bodies. Locators and historical receipts are
//! never sufficient without the original record and the held native entity.
use std::{ffi::OsStr, sync::{Mutex, MutexGuard, TryLockError}};

use sha2::{Digest, Sha256};
use yichen_contracts::{ComponentUserDataDownloadOperation, TransferCommitReceipt, TransferObjectRef};
use yichen_transfer::core::CoreError;

use super::{journal::RecordError, record::{ReceiverRecord, ResumeOwner}, recovery::{DestinationPurpose, Recovery},
    sink::snapshot_revision, platform::{NativeError, NativeFiles, ObjectSnapshot, OperationLease,
        RemoteDirectory, RemoteFile, RemoteOwnedStaging, RemotePrivateDirectory, WorkerRecord, consume_live_owned,
        encode_path, entity, open_owned, require_cold_entity}};

pub(super) struct CompletedExpectation<'a> {
    pub source: &'a TransferObjectRef,
    pub total_bytes: u64,
    pub sha256: &'a str,
}

pub(super) struct CompletedUserDataExpectation<'a> {
    pub result_id: &'a str,
    pub component_id: &'a str,
    pub relative_path: &'a str,
    pub operation: ComponentUserDataDownloadOperation,
    pub host_prepared_fingerprint: &'a str,
}

/// A continuing original result capability, not a new registry or receipt.
/// It keeps no client/Core, port, execution permit or bulk permit alive.
pub(crate) struct NativeUserDataReader { body: Mutex<LiveUserDataBody> }
struct LiveUserDataBody {
    record: ReceiverRecord<WorkerRecord>,
    parent: RemoteDirectory,
    file: Option<RemoteFile>,
    removal: Option<RemoteOwnedStaging>,
    snapshot: ObjectSnapshot,
    _operation: OperationLease,
    removed: bool,
    io_unknown: bool,
}

impl NativeUserDataReader {
    fn held(&self) -> Result<MutexGuard<'_, LiveUserDataBody>, CoreError> {
        self.body.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => CoreError::Conflict,
            TryLockError::Poisoned(_) => CoreError::EffectUncertain,
        })
    }

    pub(super) fn from_confirmed(record: ReceiverRecord<WorkerRecord>, parent: RemoteDirectory,
        file: RemoteFile, operation: OperationLease) -> Result<Self, CoreError> {
        let facts = record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        let receipt = facts.receipt.as_ref().ok_or(CoreError::InvalidState)?;
        if !facts.confirmed || !matches!(prepared.purpose, DestinationPurpose::PrivateUserDataResult { .. })
            || facts.userdata_prepared_fingerprint.is_none() { return Err(CoreError::InvalidState); }
        let snapshot = file.snapshot().map_err(native_error)?;
        if snapshot.directory || Some(snapshot.length) != prepared.total_bytes
            || entity(snapshot).map_err(native_error)? != prepared.selection.staging
            || entity(parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent
            || snapshot_revision(snapshot)? != receipt.object.version { return Err(CoreError::Conflict); }
        Ok(Self { body: Mutex::new(LiveUserDataBody { record, parent, file: Some(file), removal: None, snapshot, _operation: operation,
            removed: false, io_unknown: false }) })
    }

    pub(super) fn read(&self, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt, entity_fingerprint: &str,
        expected: CompletedExpectation<'_>, userdata: CompletedUserDataExpectation<'_>, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> {
        let mut body = self.held()?;
        body.qualify(owner, receipt, entity_fingerprint, expected, userdata)?;
        if body.removed { return Err(CoreError::InvalidState); }
        body.current()?;
        if length > 32_768 { return Err(CoreError::LimitExceeded); }
        let output = {
            let LiveUserDataBody { record, file, snapshot, .. } = &mut *body;
            read_verified_range(file.as_mut().ok_or(CoreError::InvalidState)?, *snapshot, record.facts(), offset, length)?
        };
        body.current()?;
        Ok(output)
    }

    pub(super) fn release(&self, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt, entity_fingerprint: &str,
        expected: CompletedExpectation<'_>, userdata: CompletedUserDataExpectation<'_>,
        parent: impl FnOnce() -> Result<RemotePrivateDirectory, CoreError>, current: impl Fn() -> Result<(), CoreError>) -> Result<(), CoreError> {
        let mut body = self.held()?;
        let total_bytes = expected.total_bytes;
        body.qualify(owner, receipt, entity_fingerprint, expected, userdata)?;
        if body.removed { return Ok(()); }
        body.current()?;
        let private = parent()?;
        let prepared = body.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if entity(private.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent {
            return Err(CoreError::Conflict);
        }
        let name = prepared.selection.file_name.clone();
        current()?;
        body.io_unknown = true;
        let file = body.file.take().ok_or(CoreError::EffectUncertain)?;
        body.removal = Some(consume_live_owned(&private, OsStr::new(&name), file, body.snapshot,
            total_bytes).map_err(|_| CoreError::EffectUncertain)?);
        current().map_err(|_| CoreError::EffectUncertain)?;
        body.removal.as_mut().ok_or(CoreError::EffectUncertain)?.remove_owned().map_err(|_| CoreError::EffectUncertain)?;
        current().map_err(|_| CoreError::EffectUncertain)?;
        body.removal = None;
        body.removed = true; body.io_unknown = false;
        Ok(())
    }
}
impl LiveUserDataBody {
    fn qualify(&self, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt, entity_fingerprint: &str,
        expected: CompletedExpectation<'_>, userdata: CompletedUserDataExpectation<'_>) -> Result<(), CoreError> {
        if self.io_unknown { return Err(CoreError::EffectUncertain); }
        let facts = self.record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if !facts.confirmed || prepared.record_id != owner.record_id || prepared.source_id != owner.source_id
            || &prepared.actor != owner.actor || prepared.receiver.storage_owner != owner.storage_owner
            || facts.receipt.as_ref() != Some(receipt) || prepared.source.as_ref() != Some(expected.source)
            || prepared.total_bytes != Some(expected.total_bytes) || prepared.expected_sha256.as_deref() != Some(expected.sha256)
            || receipt.sha256 != expected.sha256 || prepared.selection.staging.fingerprint().map_err(record_error)? != entity_fingerprint
            || facts.userdata_prepared_fingerprint.as_deref() != Some(userdata.host_prepared_fingerprint)
            || !matches!(&prepared.purpose, DestinationPurpose::PrivateUserDataResult { result_id, component_id, relative_path, operation }
                if result_id == userdata.result_id && component_id == userdata.component_id
                    && relative_path == userdata.relative_path && *operation == userdata.operation) { return Err(CoreError::Conflict); }
        Ok(())
    }
    fn current(&self) -> Result<(), CoreError> {
        let prepared = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if entity(self.parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent
            || self.file.as_ref().ok_or(CoreError::InvalidState)?.snapshot().map_err(native_error)? != self.snapshot { return Err(CoreError::Conflict); }
        Ok(())
    }
}

/// A live native read lease, not serializable and never sent to the renderer.
/// The caller retains its current source/member/permission guard separately.
pub(super) struct CompletedBody {
    record: ReceiverRecord<WorkerRecord>,
    parent: RemotePrivateDirectory,
    read_parent: RemoteDirectory,
    _operation: OperationLease,
}

impl CompletedBody {
    pub(super) fn open(native: &NativeFiles, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt,
        entity_fingerprint: &str, expected: CompletedExpectation<'_>) -> Result<Self, CoreError> {
        Self::open_for_purpose(native, owner, receipt, entity_fingerprint, expected, None, None)
    }

    pub(super) fn open_userdata(native: &NativeFiles, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt,
        entity_fingerprint: &str, expected: CompletedExpectation<'_>, userdata: CompletedUserDataExpectation<'_>)
        -> Result<Self, CoreError> {
        Self::open_for_purpose(native, owner, receipt, entity_fingerprint, expected, Some(userdata), None)
    }

    pub(super) fn open_media(native: &NativeFiles, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt,
        entity_fingerprint: &str, expected: CompletedExpectation<'_>, media: super::media_port::CompletedMediaExpectation<'_>)
        -> Result<Self, CoreError> {
        Self::open_for_purpose(native, owner, receipt, entity_fingerprint, expected, None, Some(media))
    }

    fn open_for_purpose(native: &NativeFiles, owner: ResumeOwner<'_>, receipt: &TransferCommitReceipt,
        entity_fingerprint: &str, expected: CompletedExpectation<'_>, userdata: Option<CompletedUserDataExpectation<'_>>,
        media: Option<super::media_port::CompletedMediaExpectation<'_>>)
        -> Result<Self, CoreError> {
        let operation = native.admit_operation(owner.record_id).map_err(native_error)?;
        let storage = if userdata.is_none() && media.is_none() {
            native.read_completed_record(owner.record_id)
        } else { native.reopen_record(owner.record_id) }.map_err(native_error)?;
        let record = ReceiverRecord::recover(storage, owner).map_err(record_error)?;
        let facts = record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        let purpose_matches = match (&prepared.purpose, &userdata, &media) {
            (DestinationPurpose::PrivateAppearanceCache { .. }, None, None) => true,
            (DestinationPurpose::PrivateUserDataResult { result_id, component_id, relative_path, operation }, Some(expected), None) =>
                result_id == expected.result_id && component_id == expected.component_id && relative_path == expected.relative_path
                    && *operation == expected.operation && facts.userdata_prepared_fingerprint.as_deref() == Some(expected.host_prepared_fingerprint),
            (DestinationPurpose::PrivateMediaResult { result_id, component_id, originating_instance_id,
                entry_ref, expected_revision }, None, Some(expected)) =>
                result_id == expected.result_id && component_id == expected.component_id
                    && originating_instance_id == expected.originating_instance_id && entry_ref == expected.entry_ref
                    && expected_revision == expected.expected_revision,
            _ => false,
        };
        let digest_matches = if media.is_some() {
            expected.source.domain == "system.local_file_manager"
                && facts.commit_sha256.as_deref() == Some(expected.sha256)
                && prepared.expected_sha256.as_deref().is_none_or(|sha| sha == expected.sha256)
        } else { prepared.expected_sha256.as_deref() == Some(expected.sha256) };
        if !facts.confirmed || facts.receipt.as_ref() != Some(receipt) || !purpose_matches
            || prepared.source.as_ref() != Some(expected.source) || prepared.total_bytes != Some(expected.total_bytes)
            || !digest_matches
            || receipt.sha256 != expected.sha256 || prepared.selection.staging.fingerprint().map_err(record_error)? != entity_fingerprint {
            return Err(CoreError::Conflict);
        }
        require_cold_entity(&prepared.selection.parent).map_err(native_error)?;
        require_cold_entity(&prepared.selection.staging).map_err(native_error)?;
        let (read_parent, parent, fixed_path) = if userdata.is_some() {
            native.userdata_parent(&prepared.receiver.storage_owner, false)
        } else { native.cache_parent(&prepared.receiver.storage_owner, false) }.map_err(native_error)?;
        // Stored paths are recovery hints only. The fixed native root wins.
        if encode_path(&fixed_path).map_err(native_error)? != prepared.selection.parent_path_native
            || entity(parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent {
            return Err(CoreError::Conflict);
        }
        Ok(Self { record, parent, read_parent, _operation: operation })
    }

    pub(super) fn inspect(&self) -> Result<(), CoreError> {
        self.read_handle().map(|_| ())
    }

    /// One bounded read verifies the original complete chunk hashes and returns
    /// the requested bytes. It never hashes the whole body before each range.
    pub(super) fn read_range(&self, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        let facts = self.record.facts();
        let descriptor = facts.descriptor.as_ref().ok_or(CoreError::InvalidState)?;
        let end = offset.checked_add(u64::from(length)).ok_or(CoreError::LimitExceeded)?;
        if length == 0 || length > 1_048_576 || end > descriptor.total_bytes { return Err(CoreError::LimitExceeded); }
        let (mut file, snapshot) = self.read_handle()?;
        read_verified_range(&mut file, snapshot, facts, offset, length)
    }

    /// Removal requires cache-only purpose and the recorded actual entity, not
    /// an intact checksum. Corrupt owned bytes may be retired; a replacement
    /// user file cannot. Original acceptance/journal/receipt are untouched.
    pub(super) fn remove_owned(self) -> Result<(), CoreError> {
        let prepared = self.record.facts().preparation.as_ref().ok_or(CoreError::InvalidState)?;
        let expected = &prepared.selection.staging;
        if entity(self.parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent {
            return Err(CoreError::Conflict);
        }
        let mut held = open_owned(&self.parent, OsStr::new(&prepared.selection.file_name),
            expected, prepared.total_bytes.ok_or(CoreError::InvalidState)?).map_err(native_error)?;
        if entity(held.snapshot().map_err(native_error)?).map_err(native_error)? != *expected { return Err(CoreError::Conflict); }
        held.remove_owned().map_err(native_error)
    }

    fn read_handle(&self) -> Result<(RemoteFile, ObjectSnapshot), CoreError> {
        let facts = self.record.facts();
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if entity(self.parent.snapshot().map_err(native_error)?).map_err(native_error)? != prepared.selection.parent {
            return Err(CoreError::Conflict);
        }
        // Private open_staging is a write capability. Read through a plain held
        // directory instead, so inspection does not reacquire a writer.
        let file = self.read_parent.open_file(OsStr::new(&prepared.selection.file_name), false).map_err(native_error)?;
        let snapshot = file.snapshot().map_err(native_error)?;
        if snapshot.directory || Some(snapshot.length) != prepared.total_bytes
            || entity(snapshot).map_err(native_error)? != prepared.selection.staging
            || snapshot_revision(snapshot)? != facts.receipt.as_ref().ok_or(CoreError::InvalidState)?.object.version {
            return Err(CoreError::Conflict);
        }
        Ok((file, snapshot))
    }
}

pub(super) fn read_verified_range(file: &mut RemoteFile, snapshot: ObjectSnapshot, facts: &Recovery,
    offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
    let descriptor = facts.descriptor.as_ref().ok_or(CoreError::InvalidState)?;
    let end = offset.checked_add(u64::from(length)).ok_or(CoreError::LimitExceeded)?;
    if length > 1_048_576 || end > descriptor.total_bytes { return Err(CoreError::LimitExceeded); }
    if length == 0 {
        if file.snapshot().map_err(native_error)? != snapshot { return Err(CoreError::Conflict); }
        return Ok(Vec::new());
    }
    let mut output = Vec::with_capacity(length as usize);
    let mut chunk_offset = offset / u64::from(descriptor.chunk_bytes) * u64::from(descriptor.chunk_bytes);
    while chunk_offset < end {
        let chunk = facts.chunks.get(&chunk_offset).ok_or(CoreError::Integrity)?;
        let bytes = file.read_range(snapshot, chunk_offset, chunk.length).map_err(native_error)?;
        if format!("{:x}", Sha256::digest(&bytes)) != chunk.sha256 { return Err(CoreError::Integrity); }
        let begin = offset.saturating_sub(chunk_offset) as usize;
        let stop = (end - chunk_offset).min(u64::from(chunk.length)) as usize;
        output.extend_from_slice(bytes.get(begin..stop).ok_or(CoreError::Integrity)?);
        chunk_offset = chunk_offset.checked_add(u64::from(chunk.length)).ok_or(CoreError::Integrity)?;
    }
    if output.len() != length as usize || file.snapshot().map_err(native_error)? != snapshot { return Err(CoreError::Conflict); }
    Ok(output)
}

fn record_error(error: RecordError) -> CoreError {
    match error { RecordError::Limited => CoreError::LimitExceeded, RecordError::Invalid => CoreError::InvalidContract,
        RecordError::Quarantined | RecordError::Unavailable => CoreError::EffectUncertain }
}
fn native_error(error: NativeError) -> CoreError {
    match error { NativeError::Conflict | NativeError::VersionConflict => CoreError::Conflict,
        NativeError::LimitExceeded => CoreError::LimitExceeded, NativeError::EffectUncertain => CoreError::EffectUncertain,
        _ => CoreError::StorageUnavailable }
}
