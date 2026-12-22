#![forbid(unsafe_code)]

use std::fmt;
use std::fs::{self, File};
#[cfg(not(windows))]
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::Path;
#[cfg(any(test, not(windows)))]
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::UNIX_EPOCH;

#[cfg(not(windows))]
use getrandom::fill;
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, FileReferenceCapability, FileReferenceKind,
    JobState, LocalTransferRequest, RemoteDownloadRequest, Retryability, TRANSFER_CHUNK_BYTES,
    TRANSFER_DEFAULT_CONCURRENCY, TaskProgress, TransferRecord,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope, ScopedUserSaveTarget};
#[cfg(not(windows))]
use yichen_files::staged_publication::{NewPublicationError, publish_adjacent_new_file};
#[cfg(windows)]
use yichen_files::staged_publication::{NewFileStage, NewFileTarget, NewPublicationError};
#[cfg(windows)]
use yichen_files::local_save::{LocalOverwriteGate, LocalSaveOutcome, LocalSaveOwner, publish_new_with_gate};
use yichen_jobs::{
    JobCleanupReason, JobControl, JobExecutionContext, JobStepHandler, JobStepOutcome,
};

#[path = "conversation.rs"]
mod conversation;
#[path = "conversation_media.rs"]
mod conversation_media;
#[path = "remote.rs"]
mod remote;
#[path = "storage.rs"]
mod storage;
#[path = "task_store.rs"]
mod task_store;
#[path = "host_session.rs"]
mod host_session;

pub const CONVERSATION_RECEIVE_CACHE_SCHEMA_VERSION:u16=1;
pub const CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION:u16=1;

pub use conversation::{
    BeichenLocalAttachmentScope, LocalConversationAttachmentPayload, LOCAL_CONVERSATION_COPY_LIMIT_BYTES,
    ConversationAttachmentPreviewContent, ConversationAttachmentPreviewLease,
    ConversationAttachmentSidecarPayload, ConversationAttachmentStore,
    ConversationReceivedMediaRunHold,
    ConversationMemeSnapshotRefV2, ConversationMemeSnapshotRequestV2, ConversationMemeSnapshotProducerV2,
    ConversationMemeSnapshotResultV2, ConversationSubmittedMediaRunHold,
    ConversationAttachmentCacheRetention, DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS,
    ConversationGeneratedChartRefV1, ConversationGeneratedChartRequestV1, ConversationGeneratedChartResultV1,
    ConversationGeneratedChartSourceV1, ConversationGeneratedChartProducerV1, ConversationSubmittedMediaKind,
    CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V2,
    CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3,
};
pub use conversation_media::{ConversationMediaSnapshotStore, ConversationMediaUploadStage,
    VerifiedConversationMediaSnapshot, VerifiedConversationFileSnapshot, validate_conversation_media_bytes};

pub use remote::{
    RemoteChunkSource, RemoteDownloadCheckpoint, RemoteDownloadOutcome, RemoteSourceError,
    RemoteSourceFingerprint, discard_remote_download_checkpoint, download_remote_file,
};
pub use storage::{PostgresTransferStore, StoredRemoteCheckpoint, transfer_migration_set};
pub use crate::shared_scheduler::{HostSchedulerSnapshot, SharedTransferScheduler, TransferQuantumPermit};
pub use task_store::{CanonicalTransferTask, CanonicalTransferWorkerLease, CanonicalTransferTerminalReason,
    DISCONNECTION_RETENTION_MS, TaskTicketGrant, TaskVisibility, CanonicalTransferPurpose,
    ComponentAssetBinding, ComponentUserDataBinding, CANONICAL_TRANSFER_PURPOSE_MAX_BYTES,
    CanonicalTransferIntake, CanonicalTransferPreparation, ClaimedUserDataFinalization,
    ComponentUserDataFinalization, ComponentUserDataFinalizationIntent,
    ComponentUserDataFinalizationPhase, UserDataFinalizationClaimOutcome};
pub use host_session::{CanonicalTaskJournal, PersistedTransferSession};

pub const LOCAL_TRANSFER_STEP_OPERATION: &str = "transfer.local_copy";
pub const REMOTE_DOWNLOAD_STEP_OPERATION: &str = "transfer.remote_download";

pub trait TransferPrivateStore: Send + Sync + 'static {
    fn load(&self, job_id: &str, step_id: &str) -> Result<LocalTransferRequest, TransferError>;

    fn store_completed(&self, record: &TransferRecord) -> Result<(), TransferError>;
}

pub struct TransferConcurrencyGate {
    limit: u32,
    active: Mutex<u32>,
    wake: Condvar,
}

impl Default for TransferConcurrencyGate {
    fn default() -> Self {
        Self {
            limit: TRANSFER_DEFAULT_CONCURRENCY,
            active: Mutex::new(0),
            wake: Condvar::new(),
        }
    }
}

impl TransferConcurrencyGate {
    pub fn new(limit: u32) -> Result<Self, TransferError> {
        if limit == 0 || limit > 32 {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        Ok(Self {
            limit,
            active: Mutex::new(0),
            wake: Condvar::new(),
        })
    }

    fn acquire(&self) -> Result<TransferPermit<'_>, TransferError> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| TransferError::new(TransferErrorKind::ConcurrencyUnavailable))?;
        while *active >= self.limit {
            active = self
                .wake
                .wait(active)
                .map_err(|_| TransferError::new(TransferErrorKind::ConcurrencyUnavailable))?;
        }
        *active = active
            .checked_add(1)
            .ok_or_else(|| TransferError::new(TransferErrorKind::ConcurrencyUnavailable))?;
        Ok(TransferPermit { gate: self })
    }
}

struct TransferPermit<'a> {
    gate: &'a TransferConcurrencyGate,
}

impl Drop for TransferPermit<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.gate.active.lock() {
            *active = active.saturating_sub(1);
            self.gate.wake.notify_one();
        }
    }
}

pub trait RemoteDownloadPrivateStore: Send + Sync + 'static {
    fn load_remote_request(
        &self,
        job_id: &str,
        step_id: &str,
    ) -> Result<RemoteDownloadRequest, TransferError>;

    fn load_remote_checkpoint(
        &self,
        transfer_id: &str,
    ) -> Result<Option<StoredRemoteCheckpoint>, TransferError>;

    fn save_remote_checkpoint(
        &self,
        transfer_id: &str,
        checkpoint: &RemoteDownloadCheckpoint,
        expected_revision: Option<u64>,
        now_unix_ms: u64,
    ) -> Result<u64, TransferError>;

    fn delete_remote_checkpoint(
        &self,
        transfer_id: &str,
        expected_revision: u64,
    ) -> Result<(), TransferError>;
}

pub struct RemoteDownloadStepHandler<R, S> {
    registry: Arc<ControlledFileRegistry>,
    scope: FileAccessScope,
    source: Arc<R>,
    store: Arc<S>,
    concurrency: Arc<TransferConcurrencyGate>,
}

impl<R, S> RemoteDownloadStepHandler<R, S> {
    #[must_use]
    pub fn new(
        registry: Arc<ControlledFileRegistry>,
        scope: FileAccessScope,
        source: Arc<R>,
        store: Arc<S>,
        concurrency: Arc<TransferConcurrencyGate>,
    ) -> Self {
        Self {
            registry,
            scope,
            source,
            store,
            concurrency,
        }
    }
}

impl<R, S> JobStepHandler for RemoteDownloadStepHandler<R, S>
where
    R: RemoteChunkSource + 'static,
    S: RemoteDownloadPrivateStore,
{
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        let _permit = match self.concurrency.acquire() {
            Ok(permit) => permit,
            Err(error) => return failed_transfer(context, error, Some(1_000)),
        };
        let request = match self
            .store
            .load_remote_request(&context.job().job_id, &context.step().step_id)
        {
            Ok(request) => request,
            Err(error) => return failed_transfer(context, error, None),
        };
        let stored = match self.store.load_remote_checkpoint(&request.transfer_id) {
            Ok(stored) => stored,
            Err(error) => return failed_transfer(context, error, None),
        };
        let mut checkpoint_revision = stored.as_ref().map(|stored| stored.revision);
        let checkpoint = stored.map(|stored| stored.checkpoint);
        let outcome = download_remote_file(
            &self.registry,
            &self.scope,
            &request,
            self.source.as_ref(),
            checkpoint,
            now_unix_ms(),
            |progress, checkpoint| {
                let next = self.store.save_remote_checkpoint(
                    &request.transfer_id,
                    checkpoint,
                    checkpoint_revision,
                    now_unix_ms(),
                )?;
                checkpoint_revision = Some(next);
                match context.safe_point(progress, Some(request.transfer_id.clone())) {
                    Ok(JobControl::Continue) => Ok(true),
                    Ok(JobControl::Paused | JobControl::Cancelled) => Ok(false),
                    Err(_) => Err(TransferError::new(TransferErrorKind::ControlUnavailable)),
                }
            },
        );
        match outcome {
            Ok(RemoteDownloadOutcome::Completed { size_bytes }) => {
                if let Some(revision) = checkpoint_revision {
                    let _ = self
                        .store
                        .delete_remote_checkpoint(&request.transfer_id, revision);
                }
                JobStepOutcome::Succeeded(
                    TaskProgress::new(size_bytes, Some(size_bytes), None)
                        .expect("completed remote transfer progress is valid"),
                )
            }
            Ok(RemoteDownloadOutcome::Stopped(checkpoint)) => {
                if context.job().state == JobState::Cancelled {
                    let _ = discard_remote_download_checkpoint(
                        &self.registry,
                        &self.scope,
                        &request,
                        &checkpoint,
                        now_unix_ms(),
                    );
                    if let Some(revision) = checkpoint_revision {
                        let _ = self
                            .store
                            .delete_remote_checkpoint(&request.transfer_id, revision);
                    }
                }
                JobStepOutcome::Stopped
            }
            Ok(RemoteDownloadOutcome::Interrupted(_)) => failed_transfer(
                context,
                TransferError::new(TransferErrorKind::NetworkInterrupted),
                Some(5_000),
            ),
            Err(error) => {
                if let Some(revision) = checkpoint_revision {
                    let _ = self
                        .store
                        .delete_remote_checkpoint(&request.transfer_id, revision);
                }
                failed_transfer(context, error, None)
            }
        }
    }
}

pub struct LocalTransferStepHandler<S> {
    registry: Arc<ControlledFileRegistry>,
    scope: FileAccessScope,
    store: Arc<S>,
    concurrency: Arc<TransferConcurrencyGate>,
}

impl<S> LocalTransferStepHandler<S> {
    #[must_use]
    pub fn new(
        registry: Arc<ControlledFileRegistry>,
        scope: FileAccessScope,
        store: Arc<S>,
        concurrency: Arc<TransferConcurrencyGate>,
    ) -> Self {
        Self {
            registry,
            scope,
            store,
            concurrency,
        }
    }
}

impl<S: TransferPrivateStore> JobStepHandler for LocalTransferStepHandler<S> {
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        let _permit = match self.concurrency.acquire() {
            Ok(permit) => permit,
            Err(error) => return failed_transfer(context, error, Some(1_000)),
        };
        let request = match self
            .store
            .load(&context.job().job_id, &context.step().step_id)
        {
            Ok(request) if request.validate().is_ok() => request,
            Ok(_) => {
                return failure(
                    context,
                    "transfer.request_invalid",
                    ErrorCategory::Validation,
                );
            }
            Err(error) => {
                return JobStepOutcome::Failed {
                    error: transfer_error(context, error),
                    retry_after_ms: None,
                };
            }
        };
        let result = copy_local_file(
            &self.registry,
            &self.scope,
            &request,
            now_unix_ms(),
            |progress| match context.safe_point(progress, None) {
                Ok(JobControl::Continue) => Ok(true),
                Ok(JobControl::Paused | JobControl::Cancelled) => Ok(false),
                Err(_) => Err(TransferError::new(TransferErrorKind::ControlUnavailable)),
            },
        );
        match result {
            Ok(LocalCopyOutcome::Stopped) => JobStepOutcome::Stopped,
            Ok(LocalCopyOutcome::Completed { size_bytes }) => {
                let record = TransferRecord {
                    transfer_id: request.transfer_id,
                    job_id: context.job().job_id.clone(),
                    direction: yichen_contracts::TransferDirection::LocalCopy,
                    state: yichen_contracts::TransferState::Completed,
                    source_reference_id: request.source_reference_id,
                    target_reference_id: request.target_reference_id,
                    size_bytes,
                    progress: TaskProgress::new(size_bytes, Some(size_bytes), None)
                        .expect("completed transfer progress is valid"),
                    error: None,
                    revision: 1,
                };
                if let Err(error) = self.store.store_completed(&record) {
                    return JobStepOutcome::Failed {
                        error: transfer_error(context, error),
                        retry_after_ms: None,
                    };
                }
                JobStepOutcome::Succeeded(record.progress)
            }
            Err(error) => JobStepOutcome::Failed {
                error: transfer_error(context, error),
                retry_after_ms: None,
            },
        }
    }

    fn cleanup(
        &self,
        _job: &yichen_contracts::JobRecord,
        _step: &yichen_contracts::JobStep,
        _reason: JobCleanupReason,
    ) -> Result<(), Box<ErrorEnvelope>> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalCopyOutcome {
    Completed { size_bytes: u64 },
    Stopped,
}

pub fn copy_local_file(
    registry: &ControlledFileRegistry,
    scope: &FileAccessScope,
    request: &LocalTransferRequest,
    now_unix_ms: u64,
    safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    copy_local_file_with_mode(
        registry,
        scope,
        request,
        now_unix_ms,
        LocalCopyTarget::Create,
        #[cfg(windows)]
        None,
        safe_point,
    )
}

/// Legacy non-Windows replacement. A Windows registry reference alone never
/// supplies the original native dialog and recovery proof for an overwrite.
pub fn replace_local_file(
    registry: &ControlledFileRegistry,
    scope: &FileAccessScope,
    request: &LocalTransferRequest,
    now_unix_ms: u64,
    safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    #[cfg(windows)]
    {
        let _ = (registry, scope, request, now_unix_ms, safe_point);
        Err(TransferError::new(TransferErrorKind::ReferenceRejected))
    }
    #[cfg(not(windows))]
    copy_local_file_with_mode(
        registry,
        scope,
        request,
        now_unix_ms,
        LocalCopyTarget::Replace,
        safe_point,
    )
}

pub(crate) fn copy_to_scoped_user_save_target(
    scope: &FileAccessScope,
    request: &LocalTransferRequest,
    target: &ScopedUserSaveTarget<'_>,
    now_unix_ms: u64,
    safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    copy_local_file_with_mode(
        target.registry(), scope, request, now_unix_ms, LocalCopyTarget::Selected(target),
        #[cfg(windows)]
        None,
        safe_point,
    )
}

#[cfg(windows)]
struct NativeSaveAuthority<'a> {
    owner: Option<&'a LocalSaveOwner>,
    operation: &'a str,
    gate: &'a mut dyn LocalOverwriteGate,
}

#[cfg(windows)]
fn copy_to_native_user_save_target(
    scope: &FileAccessScope,
    request: &LocalTransferRequest,
    target: &ScopedUserSaveTarget<'_>,
    now_unix_ms: u64,
    authority: NativeSaveAuthority<'_>,
    safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    copy_local_file_with_mode(
        target.registry(), scope, request, now_unix_ms, LocalCopyTarget::Selected(target),
        Some(authority), safe_point,
    )
}

enum LocalCopyTarget<'a> {
    Create,
    #[cfg(not(windows))]
    Replace,
    Selected(&'a ScopedUserSaveTarget<'a>),
}

fn copy_local_file_with_mode(
    registry: &ControlledFileRegistry,
    scope: &FileAccessScope,
    request: &LocalTransferRequest,
    now_unix_ms: u64,
    mode: LocalCopyTarget<'_>,
    #[cfg(windows)]
    authority: Option<NativeSaveAuthority<'_>>,
    mut safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    request
        .validate()
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
    let target_capability = match &mode {
        LocalCopyTarget::Create => FileReferenceCapability::Create,
        #[cfg(not(windows))]
        LocalCopyTarget::Replace => FileReferenceCapability::Write,
        LocalCopyTarget::Selected(selected) => {
            let reference = selected.reference();
            if reference.reference_id != request.target_reference_id {
                return Err(TransferError::new(TransferErrorKind::ReferenceRejected));
            }
            if reference.capabilities.contains(&FileReferenceCapability::Create) {
                FileReferenceCapability::Create
            } else {
                FileReferenceCapability::Write
            }
        }
    };
    let replace = target_capability == FileReferenceCapability::Write;
    let source = registry
        .resolve(
            &request.source_reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )
        .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
    let target = registry
        .resolve(
            &request.target_reference_id,
            scope,
            target_capability,
            now_unix_ms,
        )
        .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
    if source.kind() != FileReferenceKind::File || target.kind() != FileReferenceKind::File {
        return Err(TransferError::new(TransferErrorKind::FileRequired));
    }
    #[cfg(windows)]
    if replace {
        let (LocalCopyTarget::Selected(selected), Some(NativeSaveAuthority { owner: Some(owner), operation, gate }))
            = (&mode, authority) else {
            return Err(TransferError::new(TransferErrorKind::ReferenceRejected));
        };
        return overwrite_selected_copy(source.as_path(), selected, owner, operation, gate, safe_point);
    }
    #[cfg(windows)]
    let task_create_target;
    #[cfg(windows)]
    let new_target = match &mode {
        LocalCopyTarget::Selected(selected) => selected.create_target()
            .ok_or_else(|| TransferError::new(TransferErrorKind::ReferenceRejected))?,
        LocalCopyTarget::Create => {
            task_create_target = NewFileTarget::bind(target.as_path())
                .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
            &task_create_target
        }
    };
    let initial = source_fingerprint(source.as_path())?;
    let progress = TaskProgress::new(0, Some(initial.size_bytes), None)
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
    if !safe_point(progress)? {
        return Ok(LocalCopyOutcome::Stopped);
    }

    #[cfg(windows)]
    let mut output = CopyStage::Bound(new_target.stage(initial.size_bytes)
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?);
    #[cfg(not(windows))]
    let mut output = CopyStage::path(target.as_path())?;
    let Some(completed) = stream_local_source(source.as_path(), initial,
        |bytes| output.write_chunk(bytes), &mut safe_point)? else { return Ok(LocalCopyOutcome::Stopped); };
    output.sync()?;
    if source_fingerprint(source.as_path())? != initial || completed != initial.size_bytes {
        return Err(TransferError::new(TransferErrorKind::SourceChanged));
    }
    let final_progress = TaskProgress::new(completed, Some(initial.size_bytes), None)
        .map_err(|_| TransferError::new(TransferErrorKind::SourceChanged))?;
    if !safe_point(final_progress)? {
        return Ok(LocalCopyOutcome::Stopped);
    }
    #[cfg(test)]
    if !replace { tests::create_competing_target_at_publish(target.as_path()); }
    #[cfg(windows)]
    let _published = {
        let CopyStage::Bound(stage) = output;
        let result = match authority {
            Some(authority) => publish_new_with_gate(stage, authority.gate),
            None => stage.publish(),
        };
        result.map_err(|error| match error {
            NewPublicationError::Rejected => TransferError::new(TransferErrorKind::CommitFailed),
            NewPublicationError::EffectUncertain => TransferError::uncertain_commit(),
        })?
    };
    #[cfg(not(windows))]
    match output {
        CopyStage::Path { target: stage, .. } if replace => stage.commit_replace(target.as_path())?,
        CopyStage::Path { target: stage, .. } => stage.commit(target.as_path())?,
    }
    if !replace {
        registry.commit_created(&request.target_reference_id, scope, now_unix_ms).map_err(|_| {
            #[cfg(windows)]
            { TransferError::uncertain_commit() }
            #[cfg(not(windows))]
            { TransferError::new(TransferErrorKind::CommitFailed) }
        })?;
    }
    Ok(LocalCopyOutcome::Completed {
        size_bytes: completed,
    })
}

fn stream_local_source(
    source: &Path,
    initial: SourceFingerprint,
    mut write_chunk: impl FnMut(&[u8]) -> Result<(), TransferError>,
    safe_point: &mut impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<Option<u64>, TransferError> {
    let mut input = File::open(source).map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    let mut buffer = vec![0_u8; TRANSFER_CHUNK_BYTES as usize];
    let mut completed = 0_u64;
    loop {
        let read = input.read(&mut buffer).map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        if read == 0 { return Ok(Some(completed)); }
        write_chunk(&buffer[..read])?;
        completed = completed.checked_add(read as u64).ok_or_else(|| TransferError::new(TransferErrorKind::SourceChanged))?;
        let progress = TaskProgress::new(completed, Some(initial.size_bytes), None)
            .map_err(|_| TransferError::new(TransferErrorKind::SourceChanged))?;
        if !safe_point(progress)? { return Ok(None); }
    }
}

#[cfg(windows)]
fn overwrite_selected_copy(
    source: &Path,
    target: &ScopedUserSaveTarget<'_>,
    owner: &LocalSaveOwner,
    operation: &str,
    gate: &mut dyn LocalOverwriteGate,
    mut safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    let initial = source_fingerprint(source)?;
    let progress = TaskProgress::new(0, Some(initial.size_bytes), None)
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
    if !safe_point(progress)? { return Ok(LocalCopyOutcome::Stopped); }
    let mut stopped = false;
    let outcome = target.selected_target().overwrite_with(owner, operation, initial.size_bytes, |writer| {
        let completed = stream_local_source(source, initial,
            |bytes| writer.write_all(bytes).map_err(|_| TransferError::new(TransferErrorKind::IoFailure)),
            &mut safe_point)?;
        if completed.is_none() {
            stopped = true;
            return Err(TransferError::new(TransferErrorKind::ControlUnavailable));
        }
        if completed != Some(initial.size_bytes) || source_fingerprint(source)? != initial {
            return Err(TransferError::new(TransferErrorKind::SourceChanged));
        }
        let progress = TaskProgress::new(initial.size_bytes, Some(initial.size_bytes), None)
            .map_err(|_| TransferError::new(TransferErrorKind::SourceChanged))?;
        if !safe_point(progress)? {
            stopped = true;
            return Err(TransferError::new(TransferErrorKind::ControlUnavailable));
        }
        Ok(())
    }, gate);
    if stopped { return Ok(LocalCopyOutcome::Stopped); }
    match outcome? {
        LocalSaveOutcome::Saved { .. } => Ok(LocalCopyOutcome::Completed { size_bytes: initial.size_bytes }),
        LocalSaveOutcome::Failed(_) => Err(TransferError::new(TransferErrorKind::CommitFailed)),
        LocalSaveOutcome::EffectUncertain => Err(TransferError::uncertain_commit()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceFingerprint {
    size_bytes: u64,
    modified_unix_nanos: u128,
}

fn source_fingerprint(path: &Path) -> Result<SourceFingerprint, TransferError> {
    let metadata = path
        .metadata()
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    let modified = metadata
        .modified()
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    Ok(SourceFingerprint {
        size_bytes: metadata.len(),
        modified_unix_nanos: modified.as_nanos(),
    })
}

enum CopyStage {
    #[cfg(not(windows))]
    Path { output: Option<File>, target: TemporaryTarget },
    #[cfg(windows)]
    Bound(NewFileStage),
}

impl CopyStage {
    #[cfg(not(windows))]
    fn path(target: &Path) -> Result<Self, TransferError> {
        let (target, output) = TemporaryTarget::create(target)?;
        Ok(Self::Path { target, output: Some(output) })
    }

    fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), TransferError> {
        let io_failure = || TransferError::new(TransferErrorKind::IoFailure);
        match self {
            #[cfg(not(windows))]
            Self::Path { output, .. } => output.as_mut().ok_or_else(io_failure)?
                .write_all(bytes).map_err(|_| io_failure()),
            #[cfg(windows)]
            Self::Bound(stage) => stage.write_chunk(bytes).map_err(|_| io_failure()),
        }
    }

    fn sync(&mut self) -> Result<(), TransferError> {
        let io_failure = || TransferError::new(TransferErrorKind::IoFailure);
        match self {
            #[cfg(not(windows))]
            Self::Path { output, .. } => {
                let mut output = output.take().ok_or_else(io_failure)?;
                output.flush().and_then(|()| output.sync_all()).map_err(|_| io_failure())
            }
            #[cfg(windows)]
            Self::Bound(stage) => stage.sync().map_err(|_| io_failure()),
        }
    }
}

#[cfg(not(windows))]
struct TemporaryTarget {
    path: PathBuf,
    keep_on_drop: bool,
}

#[cfg(not(windows))]
impl TemporaryTarget {
    fn create(target: &Path) -> Result<(Self, File), TransferError> {
        let parent = target
            .parent()
            .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        for _ in 0..16 {
            let mut random = [0_u8; 16];
            fill(&mut random)
                .map_err(|_| TransferError::new(TransferErrorKind::RandomUnavailable))?;
            let name = format!(
                ".yichen-transfer-{}.partial",
                random
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            );
            let path = parent.join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok((Self {
                        path,
                        keep_on_drop: false,
                    }, file));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(TransferError::new(TransferErrorKind::IoFailure)),
            }
        }
        Err(TransferError::new(TransferErrorKind::RandomUnavailable))
    }

    #[cfg(not(windows))]
    fn commit(mut self, target: &Path) -> Result<(), TransferError> {
        match publish_adjacent_new_file(&self.path, target) {
            Ok(()) => {
                self.keep_on_drop = true;
                Ok(())
            }
            Err(NewPublicationError::Rejected) => Err(TransferError::new(TransferErrorKind::CommitFailed)),
            Err(NewPublicationError::EffectUncertain) => {
                self.keep_on_drop = true;
                Err(TransferError::new(TransferErrorKind::CommitFailed))
            }
        }
    }

    fn commit_replace(mut self, target: &Path) -> Result<(), TransferError> {
        if !target.is_file() {
            return Err(TransferError::new(TransferErrorKind::CommitFailed));
        }
        let parent = target
            .parent()
            .ok_or_else(|| TransferError::new(TransferErrorKind::InvalidRequest))?;
        for _ in 0..16 {
            let mut random = [0_u8; 16];
            fill(&mut random)
                .map_err(|_| TransferError::new(TransferErrorKind::RandomUnavailable))?;
            let backup = parent.join(format!(
                ".yichen-transfer-{}.backup",
                random
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            ));
            if backup.exists() {
                continue;
            }
            if fs::rename(target, &backup).is_err() {
                continue;
            }
            if fs::rename(&self.path, target).is_err() {
                let _ = fs::rename(&backup, target);
                return Err(TransferError::new(TransferErrorKind::CommitFailed));
            }
            self.keep_on_drop = true;
            let _ = fs::remove_file(backup);
            return Ok(());
        }
        Err(TransferError::new(TransferErrorKind::CommitFailed))
    }
}

#[cfg(not(windows))]
impl Drop for TemporaryTarget {
    fn drop(&mut self) {
        if !self.keep_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferErrorKind {
    InvalidRequest,
    ReferenceRejected,
    FileRequired,
    SourceChanged,
    ControlUnavailable,
    RandomUnavailable,
    IoFailure,
    CommitFailed,
    RequestNotFound,
    StorageUnavailable,
    StorageIntegrity,
    NetworkInterrupted,
    CheckpointInvalid,
    CheckpointConflict,
    ConcurrencyUnavailable,
}

pub struct TransferError {
    kind: TransferErrorKind,
    effect_uncertain: bool,
}

impl TransferError {
    pub(crate) const fn new(kind: TransferErrorKind) -> Self {
        Self { kind, effect_uncertain: false }
    }

    #[must_use]
    pub const fn kind(&self) -> TransferErrorKind {
        self.kind
    }

    #[cfg(windows)]
    const fn uncertain_commit() -> Self {
        Self { kind: TransferErrorKind::CommitFailed, effect_uncertain: true }
    }

    #[must_use]
    pub const fn effect_uncertain(&self) -> bool {
        self.effect_uncertain
    }
}

impl fmt::Debug for TransferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TransferError")
            .field("kind", &self.kind)
            .field("effect_uncertain", &self.effect_uncertain)
            .finish()
    }
}

impl fmt::Display for TransferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen transfer error: {:?}", self.kind)
    }
}

impl std::error::Error for TransferError {}

fn transfer_error(context: &JobExecutionContext, error: TransferError) -> ErrorEnvelope {
    let retryability = if error.effect_uncertain() {
        Retryability::Never
    } else if matches!(
        error.kind,
        TransferErrorKind::NetworkInterrupted | TransferErrorKind::ConcurrencyUnavailable
    ) {
        Retryability::Automatic
    } else {
        Retryability::Manual
    };
    let (code, category) = match error.kind {
        TransferErrorKind::InvalidRequest | TransferErrorKind::FileRequired => {
            ("transfer.request_invalid", ErrorCategory::Validation)
        }
        TransferErrorKind::ReferenceRejected => {
            ("transfer.reference_rejected", ErrorCategory::Authorization)
        }
        TransferErrorKind::SourceChanged => ("transfer.source_changed", ErrorCategory::Conflict),
        TransferErrorKind::RequestNotFound => {
            ("transfer.request_not_found", ErrorCategory::NotFound)
        }
        TransferErrorKind::StorageIntegrity => (
            "transfer.storage_integrity_failed",
            ErrorCategory::Integrity,
        ),
        TransferErrorKind::CheckpointInvalid => {
            ("transfer.checkpoint_invalid", ErrorCategory::Integrity)
        }
        TransferErrorKind::CheckpointConflict => {
            ("transfer.checkpoint_conflict", ErrorCategory::Conflict)
        }
        TransferErrorKind::NetworkInterrupted => (
            "transfer.network_interrupted",
            ErrorCategory::DependencyUnavailable,
        ),
        TransferErrorKind::ConcurrencyUnavailable => (
            "transfer.concurrency_unavailable",
            ErrorCategory::DependencyUnavailable,
        ),
        TransferErrorKind::ControlUnavailable
        | TransferErrorKind::RandomUnavailable
        | TransferErrorKind::IoFailure
        | TransferErrorKind::CommitFailed
        | TransferErrorKind::StorageUnavailable => {
            ("transfer.io_failed", ErrorCategory::DependencyUnavailable)
        }
    };
    error_envelope(&context.job().trace.trace_id, code, category, retryability)
}

fn failed_transfer(
    context: &JobExecutionContext,
    error: TransferError,
    retry_after_ms: Option<u64>,
) -> JobStepOutcome {
    JobStepOutcome::Failed {
        error: transfer_error(context, error),
        retry_after_ms,
    }
}

fn failure(context: &JobExecutionContext, code: &str, category: ErrorCategory) -> JobStepOutcome {
    JobStepOutcome::Failed {
        error: error_envelope(
            &context.job().trace.trace_id,
            code,
            category,
            Retryability::Manual,
        ),
        retry_after_ms: None,
    }
}

fn error_envelope(
    trace_id: &str,
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
) -> ErrorEnvelope {
    ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Error,
        trace_id,
    )
    .expect("static transfer error is valid")
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use yichen_contracts::FileReferenceRootKind;
    use yichen_files::{AllowedRootAccess, FileReferenceLifetime, TrustedAllowedRootRegistration};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static COMPETING_TARGET: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn create_competing_target_at_publish(target: &Path) {
        COMPETING_TARGET.with(|path| {
            if path.borrow().as_deref() == Some(target) {
                path.take();
                let mut file = File::create_new(target).expect("publish competitor");
                file.write_all(b"other writer's bytes").expect("competitor content");
                file.sync_all().expect("competitor sync");
            }
        });
    }

    fn fixture() -> (
        PathBuf,
        FileAccessScope,
        ControlledFileRegistry,
        LocalTransferRequest,
        Vec<u8>,
    ) {
        let root = std::env::temp_dir().join(format!(
            "yichen-transfer-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let content = vec![0x5a; TRANSFER_CHUNK_BYTES as usize * 2 + 17];
        fs::write(root.join("source.bin"), &content).expect("source");
        let root = root.canonicalize().expect("canonical root");
        let scope = FileAccessScope::new("person-01".to_owned(), Some("workspace-01".to_owned()))
            .expect("scope");
        let registry = ControlledFileRegistry::default();
        let root_id = registry
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: FileReferenceRootKind::Workspace,
                path: root.clone(),
                access: AllowedRootAccess::ReadWrite,
            })
            .expect("register root");
        let source = registry
            .issue_existing(
                &root_id,
                Path::new("source.bin"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("source reference");
        let target = registry
            .issue_new_file_target(
                &root_id,
                Path::new("target.bin"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("target reference");
        (
            root,
            scope,
            registry,
            LocalTransferRequest {
                transfer_id: "transfer-01".to_owned(),
                source_reference_id: source.reference_id,
                target_reference_id: target.reference_id,
            },
            content,
        )
    }

    #[test]
    fn local_copy_is_chunked_and_commits_only_after_final_safe_point() {
        let (root, scope, registry, request, content) = fixture();
        let mut observations = Vec::new();
        let result = copy_local_file(&registry, &scope, &request, 2, |progress| {
            observations.push(progress.completed_units);
            Ok(true)
        })
        .expect("copy");
        assert_eq!(
            result,
            LocalCopyOutcome::Completed {
                size_bytes: content.len() as u64
            }
        );
        assert_eq!(fs::read(root.join("target.bin")).expect("target"), content);
        assert!(
            registry
                .resolve(
                    &request.target_reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    2,
                )
                .is_ok()
        );
        assert_eq!(observations.first(), Some(&0));
        assert_eq!(observations.last(), Some(&(content.len() as u64)));
        assert!(observations.len() >= 4);
        assert_no_partial_files(&root);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn local_copy_never_replaces_a_name_occupied_at_publication() {
        let (root, scope, registry, request, _content) = fixture();
        let destination = root.join("target.bin");
        COMPETING_TARGET.with(|target| target.replace(Some(destination.clone())));
        let result = copy_local_file(&registry, &scope, &request, 2, |_| Ok(true));
        assert!(fs::read(&destination).expect("competitor survived") == b"other writer's bytes", "losing copy wrote the competitor's name");
        assert_eq!(result.expect_err("no create authority for the competitor").kind(), TransferErrorKind::CommitFailed);
        assert!(registry.resolve(&request.target_reference_id, &scope, FileReferenceCapability::Read, 2).is_err());
        assert_no_partial_files(&root);
    }

    #[cfg(windows)]
    #[test]
    fn local_copy_keeps_the_authorized_parent_and_created_stage_handles() {
        let (root, scope, registry, request, content) = fixture();
        let moved_parent = root.with_extension("moved");
        let moved_stage = root.join("moved-stage.bin");
        let mut witnessed = false;
        let result = copy_local_file(&registry, &scope, &request, 2, |progress| {
            if progress.completed_units > 0 && !witnessed {
                let stage = fs::read_dir(&root).unwrap().filter_map(Result::ok)
                    .find(|entry| entry.path().extension().is_some_and(|ext| ext == "partial")).unwrap();
                assert!(fs::rename(&root, &moved_parent).is_err());
                assert!(fs::rename(stage.path(), &moved_stage).is_err());
                witnessed = true;
            }
            Ok(true)
        }).unwrap();
        assert!(witnessed);
        assert_eq!(result, LocalCopyOutcome::Completed { size_bytes: content.len() as u64 });
        assert!(fs::read(root.join("target.bin")).unwrap() == content);
        assert!(!moved_parent.exists());
        assert!(!moved_stage.exists());
        assert_no_partial_files(&root);
    }

    #[cfg(windows)]
    #[test]
    fn scoped_user_save_keeps_its_parent_from_registration_through_publication() {
        let (root, scope, registry, mut request, content) = fixture();
        let parent = root.join("selected-parent");
        let moved = root.join("moved-parent");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("result.bin");
        let target = registry.register_scoped_user_save_target(scope.clone(), &path, 2, 10).unwrap();
        request.target_reference_id = target.reference().reference_id.clone();

        // The copy has not started. A path-only selection lets this rename succeed.
        assert!(fs::rename(&parent, &moved).is_err(), "ready Create target lost the selected parent before copy");
        assert!(matches!(
            copy_to_scoped_user_save_target(&scope, &request, &target, 2, |_| Ok(true)),
            Ok(LocalCopyOutcome::Completed { size_bytes }) if size_bytes == content.len() as u64,
        ));
        assert_eq!(fs::read(&path).unwrap(), content);
        assert!(!moved.exists());
        assert_no_partial_files(&parent);

        drop(target);
        assert!(matches!(registry.resolve(&request.target_reference_id, &scope, FileReferenceCapability::Read, 2),
            Err(error) if error.kind() == yichen_files::FileErrorKind::ReferenceNotFound));
        fs::rename(&parent, &moved).expect("terminal copy must release its parent");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(windows)]
    #[test]
    fn scoped_user_save_rejection_and_cancellation_release_the_target() {
        let (root, scope, registry, mut request, _) = fixture();
        for competing_leaf in [true, false] {
            let parent = root.join(format!("selected-{competing_leaf}"));
            fs::create_dir(&parent).unwrap();
            let path = parent.join("result.bin");
            {
                let target = registry.register_scoped_user_save_target(scope.clone(), &path, 2, 10).unwrap();
                request.target_reference_id = target.reference().reference_id.clone();
                if competing_leaf {
                    fs::write(&path, b"independent writer").unwrap();
                }
                let result = copy_to_scoped_user_save_target(&scope, &request, &target, 2,
                    |progress| Ok(progress.completed_units == 0));
                if competing_leaf {
                    assert!(matches!(result, Err(error) if error.kind() == TransferErrorKind::ReferenceRejected));
                    assert_eq!(fs::read(&path).unwrap(), b"independent writer");
                } else {
                    assert_eq!(result.unwrap(), LocalCopyOutcome::Stopped);
                    assert!(!path.exists());
                }
                assert_no_partial_files(&parent);
            }
            assert!(matches!(registry.resolve(&request.target_reference_id, &scope, FileReferenceCapability::Create, 2),
                Err(error) if error.kind() == yichen_files::FileErrorKind::ReferenceNotFound));
            fs::rename(&parent, parent.with_extension("moved")).expect("terminal copy must release its parent");
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn cancellation_removes_partial_file_and_never_creates_target() {
        let (root, scope, registry, request, _content) = fixture();
        let mut calls = 0;
        let result = copy_local_file(&registry, &scope, &request, 2, |_| {
            calls += 1;
            Ok(calls < 2)
        })
        .expect("stopped copy");
        assert_eq!(result, LocalCopyOutcome::Stopped);
        assert!(!root.join("target.bin").exists());
        assert_no_partial_files(&root);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn default_concurrency_gate_never_runs_more_than_two_transfers() {
        let gate = Arc::new(TransferConcurrencyGate::default());
        let active = Arc::new(AtomicU32::new(0));
        let maximum = Arc::new(AtomicU32::new(0));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let workers = (0..3)
            .map(|_| {
                let gate = Arc::clone(&gate);
                let active = Arc::clone(&active);
                let maximum = Arc::clone(&maximum);
                let release = Arc::clone(&release);
                thread::spawn(move || {
                    let _permit = gate.acquire().expect("permit");
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(current, Ordering::SeqCst);
                    let (lock, wake) = &*release;
                    let released = lock.lock().expect("release lock");
                    let _released = wake
                        .wait_while(released, |released| !*released)
                        .expect("release wait");
                    active.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect::<Vec<_>>();
        for _ in 0..100 {
            if active.load(Ordering::SeqCst) == TRANSFER_DEFAULT_CONCURRENCY {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(active.load(Ordering::SeqCst), 2);
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
        let (lock, wake) = &*release;
        *lock.lock().expect("release lock") = true;
        wake.notify_all();
        for worker in workers {
            worker.join().expect("worker");
        }
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
    }

    fn assert_no_partial_files(root: &Path) {
        assert!(fs::read_dir(root).expect("entries").all(|entry| {
            !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .ends_with(".partial")
        }));
    }
}
