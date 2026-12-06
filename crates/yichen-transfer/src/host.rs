#![forbid(unsafe_code)]

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::UNIX_EPOCH;

use getrandom::fill;
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, FileReferenceCapability, FileReferenceKind,
    JobState, LocalTransferRequest, RemoteDownloadRequest, Retryability, TRANSFER_CHUNK_BYTES,
    TRANSFER_DEFAULT_CONCURRENCY, TaskProgress, TransferRecord,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};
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
        FileReferenceCapability::Create,
        false,
        safe_point,
    )
}

/// Replaces a file explicitly selected and overwrite-confirmed by a system save dialog.
pub fn replace_local_file(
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
        FileReferenceCapability::Write,
        true,
        safe_point,
    )
}

fn copy_local_file_with_mode(
    registry: &ControlledFileRegistry,
    scope: &FileAccessScope,
    request: &LocalTransferRequest,
    now_unix_ms: u64,
    target_capability: FileReferenceCapability,
    replace: bool,
    mut safe_point: impl FnMut(TaskProgress) -> Result<bool, TransferError>,
) -> Result<LocalCopyOutcome, TransferError> {
    request
        .validate()
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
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
    let initial = source_fingerprint(source.as_path())?;
    let progress = TaskProgress::new(0, Some(initial.size_bytes), None)
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
    if !safe_point(progress)? {
        return Ok(LocalCopyOutcome::Stopped);
    }

    let temporary = TemporaryTarget::create(target.as_path())?;
    let mut input = File::open(source.as_path())
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    let mut output = temporary.open()?;
    let mut buffer = vec![0_u8; TRANSFER_CHUNK_BYTES as usize];
    let mut completed = 0_u64;
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        completed = completed
            .checked_add(read as u64)
            .ok_or_else(|| TransferError::new(TransferErrorKind::SourceChanged))?;
        let progress = TaskProgress::new(completed, Some(initial.size_bytes), None)
            .map_err(|_| TransferError::new(TransferErrorKind::SourceChanged))?;
        if !safe_point(progress)? {
            return Ok(LocalCopyOutcome::Stopped);
        }
    }
    output
        .flush()
        .and_then(|()| output.sync_all())
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    drop(output);
    if source_fingerprint(source.as_path())? != initial || completed != initial.size_bytes {
        return Err(TransferError::new(TransferErrorKind::SourceChanged));
    }
    let final_progress = TaskProgress::new(completed, Some(initial.size_bytes), None)
        .map_err(|_| TransferError::new(TransferErrorKind::SourceChanged))?;
    if !safe_point(final_progress)? {
        return Ok(LocalCopyOutcome::Stopped);
    }
    if replace {
        temporary.commit_replace(target.as_path())?;
    } else {
        temporary.commit(target.as_path())?;
        registry
            .commit_created(&request.target_reference_id, scope, now_unix_ms)
            .map_err(|_| TransferError::new(TransferErrorKind::CommitFailed))?;
    }
    Ok(LocalCopyOutcome::Completed {
        size_bytes: completed,
    })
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

struct TemporaryTarget {
    path: PathBuf,
    committed: bool,
}

impl TemporaryTarget {
    fn create(target: &Path) -> Result<Self, TransferError> {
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
                    drop(file);
                    return Ok(Self {
                        path,
                        committed: false,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(TransferError::new(TransferErrorKind::IoFailure)),
            }
        }
        Err(TransferError::new(TransferErrorKind::RandomUnavailable))
    }

    fn open(&self) -> Result<File, TransferError> {
        OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))
    }

    fn commit(mut self, target: &Path) -> Result<(), TransferError> {
        if target.exists() {
            return Err(TransferError::new(TransferErrorKind::CommitFailed));
        }
        fs::rename(&self.path, target)
            .map_err(|_| TransferError::new(TransferErrorKind::CommitFailed))?;
        self.committed = true;
        Ok(())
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
            self.committed = true;
            let _ = fs::remove_file(backup);
            return Ok(());
        }
        Err(TransferError::new(TransferErrorKind::CommitFailed))
    }
}

impl Drop for TemporaryTarget {
    fn drop(&mut self) {
        if !self.committed {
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
}

impl TransferError {
    pub(crate) const fn new(kind: TransferErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> TransferErrorKind {
        self.kind
    }
}

impl fmt::Debug for TransferError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TransferError")
            .field("kind", &self.kind)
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
    let retryability = if matches!(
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
