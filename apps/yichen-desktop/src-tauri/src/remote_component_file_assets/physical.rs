//! Shared held-native bytes for the finite component upload purposes. Domain
//! authorization and canonical task lookup remain with their original callers.
use std::{ffi::OsStr, sync::Arc};

use sha2::{Digest, Sha256};
use tauri::AppHandle;
use yichen_contracts::{AuthenticatedTransferContext, TransferActor, TransferCommitReceipt, TransferCommitStatus,
    TransferDirection, TransferObjectRef, UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState};
use yichen_file_native::{NativeError, ObjectSnapshot};
use yichen_file_worker::{RemoteDirectory, RemoteFile, RemotePrivateDirectory};
use yichen_transfer::{CanonicalTransferTask, CanonicalTransferTerminalReason};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    SourceSnapshot, TransferSink, TransferSource};

use crate::{auth::AuthenticatedInterconnectScope,
    local_file_runtime::{CapturedLocalFileDomain, captured_component_asset_parent}};
use super::locator::{StageLocator, staging_id, userdata_staging_id};

const RECEIVING_NAME: &str = "upload.stage";

#[derive(Clone, Copy)]
pub(crate) enum NativeUploadStageKind { ComponentAsset, ComponentUserData }
impl NativeUploadStageKind {
    fn domain(self) -> &'static str {
        match self { Self::ComponentAsset => "component.file_asset", Self::ComponentUserData => "component.user_data" }
    }
    fn committed_name(self) -> &'static str {
        match self { Self::ComponentAsset => "input.asset", Self::ComponentUserData => "userdata.input" }
    }
    fn staging_id(self, identity: &UnifiedTransferIdentity) -> Result<String, CoreError> {
        match self { Self::ComponentAsset => staging_id(identity), Self::ComponentUserData => userdata_staging_id(identity) }
    }
    fn validate_size(self, total_bytes: u64) -> Result<(), CoreError> {
        let maximum = match self { Self::ComponentAsset => 64 * 1024 * 1024 * 1024,
            Self::ComponentUserData => yichen_contracts::COMPONENT_USER_DATA_TRANSFER_MAX_BYTES };
        if total_bytes > maximum { return Err(CoreError::LimitExceeded); }
        Ok(())
    }
}

pub(crate) struct PreparedNativeUploadStage {
    identity: UnifiedTransferIdentity,
    actor: TransferActor,
    object: TransferObjectRef,
    staging_id: String,
    storage_owner: String,
    total_bytes: u64,
    kind: NativeUploadStageKind,
    handles: StageHandles,
}

pub(crate) struct NativeUploadStageSink {
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    storage_owner: String,
    staging_id: String,
    kind: NativeUploadStageKind,
    handles: StageHandles,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
    dispatched: bool,
    io_unknown: bool,
}

struct StageHandles {
    domain: CapturedLocalFileDomain,
    _parent: RemoteDirectory,
    private: RemotePrivateDirectory,
    locator: StageLocator,
    file: RemoteFile,
}
impl StageHandles {
    fn current(&self) -> Result<(), CoreError> {
        self.domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
        self.locator.check_parent(self.private.snapshot().map_err(native_error)?)
    }
    fn snapshot(&self, total_bytes: u64) -> Result<ObjectSnapshot, CoreError> {
        self.current()?;
        let snapshot = self.file.snapshot().map_err(native_error)?;
        self.locator.check_file(snapshot, total_bytes)?;
        self.current()?;
        Ok(snapshot)
    }
}

impl PreparedNativeUploadStage {
    pub(crate) fn object(&self) -> &TransferObjectRef { &self.object }
    pub(crate) fn staging_id(&self) -> &str { &self.staging_id }
    pub(crate) fn bind(self, descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<NativeUploadStageSink, CoreError> {
        descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if descriptor.identity != self.identity || descriptor.direction != TransferDirection::Upload
            || descriptor.sink != self.object || descriptor.total_bytes != self.total_bytes
            || context.source_id != self.identity.source_id || context.actor != self.actor { return Err(CoreError::Conflict); }
        self.handles.current()?;
        Ok(NativeUploadStageSink { descriptor, context, storage_owner: self.storage_owner, staging_id: self.staging_id,
            kind: self.kind, handles: self.handles, guard, dispatched: false, io_unknown: false })
    }
}

pub(crate) fn prepare_native_upload_stage(app: &AppHandle, host: &AuthenticatedInterconnectScope, kind: NativeUploadStageKind,
    identity: &UnifiedTransferIdentity, actor: &TransferActor, storage_owner: &str, total_bytes: u64)
    -> Result<PreparedNativeUploadStage, CoreError> {
    identity.validate().map_err(|_| CoreError::InvalidContract)?;
    actor.validate().map_err(|_| CoreError::InvalidContract)?;
    kind.validate_size(total_bytes)?;
    if storage_owner != host.native.personal_workspace_id { return Err(CoreError::Conflict); }
    let (domain, parent) = captured_component_asset_parent(app, host).map_err(|_| CoreError::SourceUnavailable)?;
    let stage_name = kind.staging_id(identity)?;
    domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
    // Existing names without the original recorded entity are uncertain,
    // never permission to adopt or delete somebody else's native object.
    let private = parent.create_private_directory(&stage_name).map_err(|error| match error {
        NativeError::Conflict | NativeError::EffectUncertain => CoreError::EffectUncertain,
        other => native_error(other),
    })?;
    let parent_snapshot = private.snapshot().map_err(|_| CoreError::EffectUncertain)?;
    let file = private.create_staging(RECEIVING_NAME).map_err(|_| CoreError::EffectUncertain)?;
    let locator = StageLocator::new(parent_snapshot, file.snapshot().map_err(|_| CoreError::EffectUncertain)?)
        .map_err(|_| CoreError::EffectUncertain)?;
    let object = TransferObjectRef { domain: kind.domain().into(), object_id: stage_name.clone(),
        version: locator.version(), binding_generation: 1 };
    object.validate().map_err(|_| CoreError::EffectUncertain)?;
    let handles = StageHandles { domain, _parent: parent, private, locator, file };
    handles.current().map_err(|_| CoreError::EffectUncertain)?;
    Ok(PreparedNativeUploadStage { identity: identity.clone(), actor: actor.clone(), object, staging_id: stage_name,
        storage_owner: storage_owner.into(), total_bytes, kind, handles })
}

pub(crate) fn resume_native_upload_stage(app: &AppHandle, host: &AuthenticatedInterconnectScope, kind: NativeUploadStageKind,
    descriptor: &UnifiedTransferDescriptor, recorded_staging_id: &str, storage_owner: &str, actor: &TransferActor)
    -> Result<PreparedNativeUploadStage, CoreError> {
    actor.validate().map_err(|_| CoreError::InvalidContract)?;
    if storage_owner != host.native.personal_workspace_id { return Err(CoreError::Conflict); }
    let (domain, parent, private, locator) = reopen_recorded_container(app, host, kind, descriptor, recorded_staging_id)?;
    let file = private.open_staging(OsStr::new(RECEIVING_NAME)).map_err(native_error)?;
    let handles = StageHandles { domain, _parent: parent, private, locator, file };
    handles.snapshot(descriptor.total_bytes)?;
    Ok(PreparedNativeUploadStage { identity: descriptor.identity.clone(), actor: actor.clone(), object: descriptor.sink.clone(),
        staging_id: recorded_staging_id.into(), storage_owner: storage_owner.into(), total_bytes: descriptor.total_bytes, kind, handles })
}

pub(crate) fn lookup_native_upload_stage_receipt(app: &AppHandle, host: &AuthenticatedInterconnectScope, kind: NativeUploadStageKind,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext, storage_owner: &str, guard: &dyn AuthorizationGuard)
    -> Result<Option<TransferCommitReceipt>, CoreError> {
    if task.actor != context.actor || task.descriptor.identity.source_id != context.source_id
        || storage_owner != host.native.personal_workspace_id { return Err(CoreError::Conflict); }
    if !matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        | UnifiedTransferState::Completed) { return Ok(None); }
    guard.authorize(context, &task.descriptor, AuthorizationPoint::RecoverReceipt)?;
    let expected_sha = task.progress.verified_sha256.as_deref().ok_or(CoreError::Integrity)?;
    let (domain, parent, private, locator) = reopen_recorded_container(app, host, kind, &task.descriptor, &task.staging_id)?;
    let directory = parent.open_directory(OsStr::new(&task.staging_id)).map_err(native_error)?;
    locator.check_parent(directory.snapshot().map_err(native_error)?)?;
    let mut file = match directory.open_file(OsStr::new(kind.committed_name()), false) {
        Ok(file) => file, Err(NativeError::NotFound) => return Ok(None), Err(error) => return Err(native_error(error)),
    };
    let snapshot = file.snapshot().map_err(native_error)?;
    locator.check_file(snapshot, task.descriptor.total_bytes)?;
    if snapshot.length != task.descriptor.total_bytes || hash_file(&mut file, snapshot)? != expected_sha { return Err(CoreError::Integrity); }
    domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
    locator.check_parent(private.snapshot().map_err(native_error)?)?;
    guard.authorize(context, &task.descriptor, AuthorizationPoint::RecoverReceipt)?;
    let receipt = receipt(&task.descriptor, context, storage_owner, expected_sha)?;
    if task.receipt.as_ref().is_some_and(|original| original != &receipt) { return Err(CoreError::ReceiptMismatch); }
    Ok(Some(receipt))
}

pub(crate) fn retire_native_upload_stage(app: &AppHandle, host: &AuthenticatedInterconnectScope, kind: NativeUploadStageKind,
    task: &CanonicalTransferTask) -> Result<(), CoreError> {
    if task.progress.state != UnifiedTransferState::Failed
        || task.terminal_reason != Some(CanonicalTransferTerminalReason::DisconnectedExpired)
        || task.disconnected_at_unix_ms.is_none() || task.receiver_acceptance.is_some() || task.receipt.is_some() {
        return Err(CoreError::Conflict);
    }
    let (domain, parent, private, locator) = reopen_recorded_container(app, host, kind, &task.descriptor, &task.staging_id)?;
    let directory = parent.open_directory(OsStr::new(&task.staging_id)).map_err(native_error)?;
    locator.check_parent(directory.snapshot().map_err(native_error)?)?;
    match directory.open_file(OsStr::new(kind.committed_name()), false) {
        Err(NativeError::NotFound) => {}, Ok(_) => return Err(CoreError::EffectUncertain), Err(error) => return Err(native_error(error)),
    }
    let mut owned = private.open_owned_staging(OsStr::new(RECEIVING_NAME), locator.file, locator.file_birth,
        task.descriptor.total_bytes).map_err(native_error)?;
    locator.check_file(owned.snapshot().map_err(native_error)?, task.descriptor.total_bytes)?;
    domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
    locator.check_parent(private.snapshot().map_err(native_error)?)?;
    owned.remove_owned().map_err(native_error)?;
    domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
    locator.check_parent(private.snapshot().map_err(native_error)?)
}

fn validate_recorded_stage(kind: NativeUploadStageKind, descriptor: &UnifiedTransferDescriptor, recorded_staging_id: &str)
    -> Result<(), CoreError> {
    descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
    kind.validate_size(descriptor.total_bytes)?;
    if descriptor.direction != TransferDirection::Upload || descriptor.sink.domain != kind.domain()
        || descriptor.sink.object_id != recorded_staging_id || descriptor.sink.binding_generation != 1
        || recorded_staging_id != kind.staging_id(&descriptor.identity)? { return Err(CoreError::Conflict); }
    StageLocator::parse(&descriptor.sink.version)?;
    Ok(())
}

pub(super) fn reopen_recorded_container(app: &AppHandle, host: &AuthenticatedInterconnectScope, kind: NativeUploadStageKind,
    descriptor: &UnifiedTransferDescriptor, recorded_staging_id: &str)
    -> Result<(CapturedLocalFileDomain, RemoteDirectory, RemotePrivateDirectory, StageLocator), CoreError> {
    validate_recorded_stage(kind, descriptor, recorded_staging_id)?;
    let locator = StageLocator::parse(&descriptor.sink.version)?;
    let (domain, parent) = captured_component_asset_parent(app, host).map_err(|_| CoreError::SourceUnavailable)?;
    domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
    let private = parent.open_private_directory(OsStr::new(recorded_staging_id), locator.parent).map_err(native_error)?;
    locator.check_parent(private.snapshot().map_err(native_error)?)?;
    domain.validate_current_scope().map_err(|_| CoreError::Revoked)?;
    Ok((domain, parent, private, locator))
}

impl NativeUploadStageSink {
    pub(crate) fn completed_source(&mut self, task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext, guard: Arc<dyn AuthorizationGuard + Send + Sync>)
        -> Result<NativeUploadStageRead<'_>, CoreError> {
        let committed = completed_receipt(task, context, &self.storage_owner)?;
        if !self.dispatched || self.io_unknown || self.descriptor != task.descriptor
            || self.staging_id != task.staging_id || self.context.actor != context.actor
            || self.context.source_id != context.source_id {
            return Err(CoreError::Conflict);
        }
        validate_recorded_stage(self.kind, &task.descriptor, &task.staging_id)?;
        guard.authorize(context, &task.descriptor, AuthorizationPoint::ReadSource)?;
        let snapshot = self.handles.snapshot(task.descriptor.total_bytes)?;
        if snapshot.length != committed.size_bytes { return Err(CoreError::Integrity); }
        let source = NativeUploadStageRead { handles: &mut self.handles, snapshot,
            descriptor: task.descriptor.clone(), context: context.clone(), receipt: committed.clone(), guard };
        source.current()?;
        Ok(source)
    }

    fn qualify(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        if descriptor != &self.descriptor || staging != self.staging_id || context != &self.context { return Err(CoreError::Conflict); }
        if self.io_unknown { return Err(CoreError::EffectUncertain); }
        self.guard.authorize(context, descriptor, point)?;
        self.handles.current()
    }
    fn read(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32,
        point: AuthorizationPoint) -> Result<Vec<u8>, CoreError> {
        self.qualify(descriptor, staging, &self.context, point)?;
        let snapshot = self.handles.snapshot(descriptor.total_bytes)?;
        let bytes = self.handles.file.read_range(snapshot, offset, length).map_err(native_error)?;
        self.qualify(descriptor, staging, &self.context, point)?;
        Ok(bytes)
    }
}
impl TransferSink for NativeUploadStageSink {
    fn expected_storage_owner(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext) -> Result<String, CoreError> {
        self.qualify(descriptor, &self.staging_id, context, AuthorizationPoint::Verify)?;
        Ok(self.storage_owner.clone())
    }
    fn write_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, bytes: &[u8]) -> Result<(), CoreError> {
        self.qualify(descriptor, staging, &self.context, AuthorizationPoint::WriteStaging)?;
        if self.dispatched || descriptor.chunk_length(offset).ok() != u32::try_from(bytes.len()).ok() { return Err(CoreError::InvalidState); }
        self.handles.snapshot(descriptor.total_bytes)?;
        self.io_unknown = true;
        self.handles.file.write_range(offset, bytes).map_err(native_error)?;
        self.io_unknown = false;
        self.qualify(descriptor, staging, &self.context, AuthorizationPoint::WriteStaging)
    }
    fn read_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.read(descriptor, staging, offset, length, AuthorizationPoint::Verify)
    }
    fn read_resume_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.read(descriptor, staging, offset, length, AuthorizationPoint::Resume)
    }
    fn qualify_resume(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        self.qualify(descriptor, staging, context, AuthorizationPoint::Resume)?;
        self.handles.snapshot(descriptor.total_bytes).map(|_| ())
    }
    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging: &str, context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        if self.dispatched { return Err(CoreError::InvalidState); }
        self.qualify(descriptor, staging, context, AuthorizationPoint::WriteStaging)?;
        self.handles.snapshot(descriptor.total_bytes).map(|_| ())
    }
    fn commit(&mut self, request: CommitRequest<'_>, context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard)
        -> Result<TransferCommitReceipt, CoreError> {
        self.qualify(request.descriptor, request.staging_id, context, AuthorizationPoint::Commit)?;
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        if self.dispatched { return Err(CoreError::EffectUncertain); }
        let snapshot = self.handles.snapshot(request.descriptor.total_bytes)?;
        if snapshot.length != request.descriptor.total_bytes || hash_file(&mut self.handles.file, snapshot)? != request.sha256 {
            return Err(CoreError::Integrity);
        }
        self.qualify(request.descriptor, request.staging_id, context, AuthorizationPoint::Commit)?;
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        // Original canonical Committing is the sole durable dispatch fact.
        self.dispatched = true; self.io_unknown = true;
        self.handles.private.receive(&self.handles.file, self.kind.committed_name()).map_err(native_error)?;
        self.handles.file.sync().map_err(native_error)?;
        let final_snapshot = self.handles.snapshot(request.descriptor.total_bytes)?;
        if hash_file(&mut self.handles.file, final_snapshot)? != request.sha256 { return Err(CoreError::Integrity); }
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        let receipt = receipt(request.descriptor, context, &self.storage_owner, request.sha256)?;
        self.io_unknown = false;
        Ok(receipt)
    }
    fn lookup_receipt(&mut self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<Option<TransferCommitReceipt>, CoreError> {
        if descriptor != &self.descriptor || context != &self.context { return Err(CoreError::Conflict); }
        self.guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        self.handles.current()?;
        // A bare cap cannot assert durable completion; the Host restoration
        // hook qualifies the original task and the committed entity.
        Ok(None)
    }
}

pub(crate) struct NativeUploadStageSource {
    handles: StageHandles,
    _directory: RemoteDirectory,
    snapshot: ObjectSnapshot,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    receipt: TransferCommitReceipt,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
}
pub(crate) struct NativeUploadStageRead<'a> {
    handles: &'a mut StageHandles,
    snapshot: ObjectSnapshot,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    receipt: TransferCommitReceipt,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>,
}

fn qualify_source_handles(handles: &StageHandles, snapshot: ObjectSnapshot,
    descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext, guard: &dyn AuthorizationGuard)
    -> Result<(), CoreError> {
    guard.authorize(context, descriptor, AuthorizationPoint::ReadSource)?;
    handles.current()?;
    if handles.file.snapshot().map_err(native_error)? != snapshot { return Err(CoreError::Conflict); }
    Ok(())
}

fn read_source_handles(handles: &mut StageHandles, snapshot: ObjectSnapshot,
    descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext, receipt: &TransferCommitReceipt,
    guard: &dyn AuthorizationGuard, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
    qualify_source_handles(handles, snapshot, descriptor, context, guard)?;
    if object != &receipt.object { return Err(CoreError::Conflict); }
    if length == 0 || length > 1_048_576 || offset.checked_add(u64::from(length)).is_none_or(|end| end > snapshot.length) {
        return Err(CoreError::LimitExceeded);
    }
    let bytes = handles.file.read_range(snapshot, offset, length).map_err(native_error)?;
    if bytes.len() != length as usize { return Err(CoreError::Integrity); }
    qualify_source_handles(handles, snapshot, descriptor, context, guard)?;
    Ok(bytes)
}

impl NativeUploadStageRead<'_> {
    fn current(&self) -> Result<(), CoreError> {
        qualify_source_handles(self.handles, self.snapshot, &self.descriptor, &self.context, self.guard.as_ref())
    }
}
impl TransferSource for NativeUploadStageRead<'_> {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.current()?;
        Ok(SourceSnapshot { object: self.receipt.object.clone(), total_bytes: self.snapshot.length })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        read_source_handles(self.handles, self.snapshot, &self.descriptor, &self.context, &self.receipt,
            self.guard.as_ref(), object, offset, length)
    }
}
impl NativeUploadStageSource {
    fn current(&self) -> Result<(), CoreError> {
        qualify_source_handles(&self.handles, self.snapshot, &self.descriptor, &self.context, self.guard.as_ref())
    }
}
impl TransferSource for NativeUploadStageSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.current()?;
        Ok(SourceSnapshot { object: self.receipt.object.clone(), total_bytes: self.snapshot.length })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        read_source_handles(&mut self.handles, self.snapshot, &self.descriptor, &self.context, &self.receipt,
            self.guard.as_ref(), object, offset, length)
    }
}

pub(crate) fn open_native_upload_stage_source(app: &AppHandle, host: &AuthenticatedInterconnectScope, kind: NativeUploadStageKind,
    task: &CanonicalTransferTask, context: &AuthenticatedTransferContext, storage_owner: &str,
    guard: Arc<dyn AuthorizationGuard + Send + Sync>) -> Result<NativeUploadStageSource, CoreError> {
    if storage_owner != host.native.personal_workspace_id { return Err(CoreError::Conflict); }
    let receipt = completed_receipt(task, context, storage_owner)?;
    guard.authorize(context, &task.descriptor, AuthorizationPoint::ReadSource)?;
    let (domain, parent, private, locator) = reopen_recorded_container(app, host, kind, &task.descriptor, &task.staging_id)?;
    let directory = parent.open_directory(OsStr::new(&task.staging_id)).map_err(native_error)?;
    locator.check_parent(directory.snapshot().map_err(native_error)?)?;
    let file = directory.open_file(OsStr::new(kind.committed_name()), false).map_err(native_error)?;
    let snapshot = file.snapshot().map_err(native_error)?;
    locator.check_file(snapshot, task.descriptor.total_bytes)?;
    if snapshot.length != receipt.size_bytes { return Err(CoreError::Integrity); }
    let source = NativeUploadStageSource { handles: StageHandles { domain, _parent: parent, private, locator, file },
        _directory: directory, snapshot, descriptor: task.descriptor.clone(), context: context.clone(), receipt: receipt.clone(), guard };
    source.current()?;
    Ok(source)
}

fn completed_receipt<'a>(task: &'a CanonicalTransferTask, context: &AuthenticatedTransferContext,
    storage_owner: &str) -> Result<&'a TransferCommitReceipt, CoreError> {
    if task.progress.state != UnifiedTransferState::Completed || task.actor != context.actor
        || task.descriptor.identity.source_id != context.source_id {
        return Err(CoreError::Conflict);
    }
    let receipt = task.receipt.as_ref().ok_or(CoreError::EffectUncertain)?;
    receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
    if receipt.status != TransferCommitStatus::Committed || receipt.identity != task.descriptor.identity
        || receipt.object != task.descriptor.sink || receipt.actor != task.actor
        || receipt.storage_owner != storage_owner || receipt.size_bytes != task.descriptor.total_bytes
        || receipt.receipt_id != task.descriptor.identity.idempotency_key || task.progress.verified_bytes != receipt.size_bytes
        || task.progress.verified_sha256.as_deref() != Some(receipt.sha256.as_str())
        || task.descriptor.expected_sha256.as_ref().is_some_and(|sha| sha != &receipt.sha256) { return Err(CoreError::ReceiptMismatch); }
    Ok(receipt)
}

fn receipt(descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext, storage_owner: &str,
    sha256: &str) -> Result<TransferCommitReceipt, CoreError> {
    let receipt = TransferCommitReceipt { identity: descriptor.identity.clone(), status: TransferCommitStatus::Committed,
        object: descriptor.sink.clone(), storage_owner: storage_owner.into(), actor: context.actor.clone(),
        size_bytes: descriptor.total_bytes, sha256: sha256.into(), receipt_id: descriptor.identity.idempotency_key.clone() };
    receipt.validate().map_err(|_| CoreError::InvalidContract)?;
    Ok(receipt)
}
fn hash_file(file: &mut RemoteFile, snapshot: ObjectSnapshot) -> Result<String, CoreError> {
    let mut hash = Sha256::new();
    let mut offset = 0;
    while offset < snapshot.length {
        let length = (snapshot.length - offset).min(1_048_576) as u32;
        let bytes = file.read_range(snapshot, offset, length).map_err(native_error)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        hash.update(bytes); offset += u64::from(length);
    }
    if file.snapshot().map_err(native_error)? != snapshot { return Err(CoreError::Conflict); }
    Ok(format!("{:x}", hash.finalize()))
}
pub(super) fn native_error(error: NativeError) -> CoreError {
    match error { NativeError::EffectUncertain => CoreError::EffectUncertain,
        NativeError::VersionConflict | NativeError::UnsafeObject | NativeError::Conflict => CoreError::Conflict,
        NativeError::AccessDenied => CoreError::AuthorizationDenied, NativeError::LimitExceeded => CoreError::LimitExceeded,
        _ => CoreError::StorageUnavailable }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upload_stage_names_are_closed_and_original_asset_names_stay_unchanged() {
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
            transfer_id: "task".into(), idempotency_key: "operation".into() };
        let asset = NativeUploadStageKind::ComponentAsset;
        let userdata = NativeUploadStageKind::ComponentUserData;
        assert_eq!(asset.staging_id(&identity).unwrap(), staging_id(&identity).unwrap());
        assert_ne!(asset.staging_id(&identity).unwrap(), userdata.staging_id(&identity).unwrap());
        assert_eq!(asset.committed_name(), "input.asset"); assert_eq!(userdata.committed_name(), "userdata.input");
        assert!(userdata.validate_size(245_760).is_ok());
        assert_eq!(userdata.validate_size(245_761), Err(CoreError::LimitExceeded));
    }
}
