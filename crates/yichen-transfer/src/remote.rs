use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use getrandom::fill;
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    FileReferenceCapability, FileReferenceKind, RemoteDownloadRequest, TRANSFER_CHUNK_BYTES,
    TaskProgress,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

use crate::{TransferError, TransferErrorKind};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSourceFingerprint {
    pub size_bytes: u64,
    pub modified_at_unix_ms: u64,
    pub version_id: String,
}

impl RemoteSourceFingerprint {
    pub fn validate(&self) -> Result<(), TransferError> {
        if self.modified_at_unix_ms == 0 || !valid_token(&self.version_id) {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDownloadCheckpoint {
    pub fingerprint: RemoteSourceFingerprint,
    pub completed_bytes: u64,
    pub temporary_id: String,
}

impl RemoteDownloadCheckpoint {
    pub fn validate(&self) -> Result<(), TransferError> {
        self.fingerprint.validate()?;
        if self.completed_bytes > self.fingerprint.size_bytes
            || self.temporary_id.len() != 32
            || !self
                .temporary_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(TransferError::new(TransferErrorKind::InvalidRequest));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteSourceError {
    Unavailable,
    SourceChanged,
    InvalidResponse,
}

pub trait RemoteChunkSource: Send + Sync {
    fn describe(
        &self,
        source_object_id: &str,
    ) -> Result<RemoteSourceFingerprint, RemoteSourceError>;

    fn read_chunk(
        &self,
        source_object_id: &str,
        version_id: &str,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, RemoteSourceError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteDownloadOutcome {
    Completed { size_bytes: u64 },
    Stopped(RemoteDownloadCheckpoint),
    Interrupted(RemoteDownloadCheckpoint),
}

pub fn download_remote_file(
    registry: &ControlledFileRegistry,
    scope: &FileAccessScope,
    request: &RemoteDownloadRequest,
    source: &dyn RemoteChunkSource,
    checkpoint: Option<RemoteDownloadCheckpoint>,
    now_unix_ms: u64,
    mut safe_point: impl FnMut(TaskProgress, &RemoteDownloadCheckpoint) -> Result<bool, TransferError>,
) -> Result<RemoteDownloadOutcome, TransferError> {
    request
        .validate()
        .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
    let target = registry
        .resolve(
            &request.target_reference_id,
            scope,
            FileReferenceCapability::Create,
            now_unix_ms,
        )
        .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
    if target.kind() != FileReferenceKind::File {
        return Err(TransferError::new(TransferErrorKind::FileRequired));
    }
    let fingerprint = source
        .describe(&request.source_object_id)
        .map_err(map_source_error)?;
    fingerprint.validate()?;
    let checkpoint = match checkpoint {
        Some(checkpoint) => {
            checkpoint.validate()?;
            if checkpoint.fingerprint != fingerprint {
                remove_checkpoint_file(target.as_path(), &checkpoint);
                return Err(TransferError::new(TransferErrorKind::SourceChanged));
            }
            checkpoint
        }
        None => RemoteDownloadCheckpoint {
            fingerprint,
            completed_bytes: 0,
            temporary_id: random_hex(16)?,
        },
    };
    let mut partial = RemotePartialTarget::open(target.as_path(), &checkpoint)?;
    let mut output = partial.file()?;
    output
        .seek(SeekFrom::Start(checkpoint.completed_bytes))
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    let mut checkpoint = checkpoint;
    let initial_progress = progress(&checkpoint)?;
    if !safe_point(initial_progress, &checkpoint)? {
        partial.preserve();
        return Ok(RemoteDownloadOutcome::Stopped(checkpoint));
    }

    while checkpoint.completed_bytes < checkpoint.fingerprint.size_bytes {
        let remaining = checkpoint
            .fingerprint
            .size_bytes
            .saturating_sub(checkpoint.completed_bytes);
        let requested = u32::try_from(remaining.min(u64::from(TRANSFER_CHUNK_BYTES)))
            .map_err(|_| TransferError::new(TransferErrorKind::InvalidRequest))?;
        let bytes = match source.read_chunk(
            &request.source_object_id,
            &checkpoint.fingerprint.version_id,
            checkpoint.completed_bytes,
            requested,
        ) {
            Ok(bytes) => bytes,
            Err(RemoteSourceError::Unavailable) => {
                partial.preserve();
                return Ok(RemoteDownloadOutcome::Interrupted(checkpoint));
            }
            Err(error) => return Err(map_source_error(error)),
        };
        if bytes.len() != requested as usize {
            return Err(TransferError::new(TransferErrorKind::StorageIntegrity));
        }
        output
            .write_all(&bytes)
            .and_then(|()| output.flush())
            .and_then(|()| output.sync_data())
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        checkpoint.completed_bytes = checkpoint
            .completed_bytes
            .checked_add(u64::from(requested))
            .ok_or_else(|| TransferError::new(TransferErrorKind::StorageIntegrity))?;
        let current_progress = progress(&checkpoint)?;
        if !safe_point(current_progress, &checkpoint)? {
            partial.preserve();
            return Ok(RemoteDownloadOutcome::Stopped(checkpoint));
        }
    }
    output
        .flush()
        .and_then(|()| output.sync_all())
        .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
    drop(output);
    let final_fingerprint = match source.describe(&request.source_object_id) {
        Ok(fingerprint) => fingerprint,
        Err(RemoteSourceError::Unavailable) => {
            partial.preserve();
            return Ok(RemoteDownloadOutcome::Interrupted(checkpoint));
        }
        Err(error) => return Err(map_source_error(error)),
    };
    if final_fingerprint != checkpoint.fingerprint {
        return Err(TransferError::new(TransferErrorKind::SourceChanged));
    }
    if !safe_point(progress(&checkpoint)?, &checkpoint)? {
        partial.preserve();
        return Ok(RemoteDownloadOutcome::Stopped(checkpoint));
    }
    partial.commit(target.as_path())?;
    registry
        .commit_created(&request.target_reference_id, scope, now_unix_ms)
        .map_err(|_| TransferError::new(TransferErrorKind::CommitFailed))?;
    Ok(RemoteDownloadOutcome::Completed {
        size_bytes: checkpoint.fingerprint.size_bytes,
    })
}

pub fn discard_remote_download_checkpoint(
    registry: &ControlledFileRegistry,
    scope: &FileAccessScope,
    request: &RemoteDownloadRequest,
    checkpoint: &RemoteDownloadCheckpoint,
    now_unix_ms: u64,
) -> Result<(), TransferError> {
    checkpoint.validate()?;
    let target = registry
        .resolve(
            &request.target_reference_id,
            scope,
            FileReferenceCapability::Create,
            now_unix_ms,
        )
        .map_err(|_| TransferError::new(TransferErrorKind::ReferenceRejected))?;
    remove_checkpoint_file(target.as_path(), checkpoint);
    Ok(())
}

fn progress(checkpoint: &RemoteDownloadCheckpoint) -> Result<TaskProgress, TransferError> {
    TaskProgress::new(
        checkpoint.completed_bytes,
        Some(checkpoint.fingerprint.size_bytes),
        None,
    )
    .map_err(|_| TransferError::new(TransferErrorKind::StorageIntegrity))
}

fn map_source_error(error: RemoteSourceError) -> TransferError {
    TransferError::new(match error {
        RemoteSourceError::Unavailable => TransferErrorKind::NetworkInterrupted,
        RemoteSourceError::SourceChanged => TransferErrorKind::SourceChanged,
        RemoteSourceError::InvalidResponse => TransferErrorKind::StorageIntegrity,
    })
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn random_hex(byte_length: usize) -> Result<String, TransferError> {
    let mut bytes = vec![0_u8; byte_length];
    fill(&mut bytes).map_err(|_| TransferError::new(TransferErrorKind::RandomUnavailable))?;
    Ok(bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>())
}

fn checkpoint_path(target: &Path, checkpoint: &RemoteDownloadCheckpoint) -> PathBuf {
    target
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(
            ".yichen-transfer-{}.partial",
            checkpoint.temporary_id
        ))
}

fn remove_checkpoint_file(target: &Path, checkpoint: &RemoteDownloadCheckpoint) {
    let _ = fs::remove_file(checkpoint_path(target, checkpoint));
}

struct RemotePartialTarget {
    path: PathBuf,
    preserve: bool,
    committed: bool,
}

impl RemotePartialTarget {
    fn open(target: &Path, checkpoint: &RemoteDownloadCheckpoint) -> Result<Self, TransferError> {
        let path = checkpoint_path(target, checkpoint);
        if checkpoint.completed_bytes == 0 {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
        } else {
            let metadata = path
                .metadata()
                .map_err(|_| TransferError::new(TransferErrorKind::CheckpointInvalid))?;
            if metadata.len() < checkpoint.completed_bytes {
                let _ = fs::remove_file(&path);
                return Err(TransferError::new(TransferErrorKind::CheckpointInvalid));
            }
            if metadata.len() > checkpoint.completed_bytes {
                OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .and_then(|file| file.set_len(checkpoint.completed_bytes))
                    .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))?;
            }
        }
        Ok(Self {
            path,
            preserve: false,
            committed: false,
        })
    }

    fn file(&self) -> Result<File, TransferError> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
            .map_err(|_| TransferError::new(TransferErrorKind::IoFailure))
    }

    fn preserve(&mut self) {
        self.preserve = true;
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
}

impl Drop for RemotePartialTarget {
    fn drop(&mut self) {
        if !self.preserve && !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::FileReferenceRootKind;
    use yichen_files::{AllowedRootAccess, FileReferenceLifetime, TrustedAllowedRootRegistration};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    struct MockRemoteSource {
        state: Mutex<MockSourceState>,
    }

    struct MockSourceState {
        content: Vec<u8>,
        fingerprint: RemoteSourceFingerprint,
        fail_once_at: Option<u64>,
        offsets: Vec<u64>,
    }

    impl MockRemoteSource {
        fn new(content: Vec<u8>, fail_once_at: Option<u64>) -> Self {
            Self {
                state: Mutex::new(MockSourceState {
                    fingerprint: RemoteSourceFingerprint {
                        size_bytes: content.len() as u64,
                        modified_at_unix_ms: 1_000,
                        version_id: "version-01".to_owned(),
                    },
                    content,
                    fail_once_at,
                    offsets: Vec::new(),
                }),
            }
        }

        fn change_version(&self) {
            let mut state = self.state.lock().expect("source state");
            state.fingerprint.modified_at_unix_ms = 2_000;
            state.fingerprint.version_id = "version-02".to_owned();
        }

        fn offsets(&self) -> Vec<u64> {
            self.state.lock().expect("source state").offsets.clone()
        }
    }

    impl RemoteChunkSource for MockRemoteSource {
        fn describe(
            &self,
            _source_object_id: &str,
        ) -> Result<RemoteSourceFingerprint, RemoteSourceError> {
            Ok(self.state.lock().expect("source state").fingerprint.clone())
        }

        fn read_chunk(
            &self,
            _source_object_id: &str,
            version_id: &str,
            offset: u64,
            max_bytes: u32,
        ) -> Result<Vec<u8>, RemoteSourceError> {
            let mut state = self.state.lock().expect("source state");
            if version_id != state.fingerprint.version_id {
                return Err(RemoteSourceError::SourceChanged);
            }
            state.offsets.push(offset);
            if state.fail_once_at == Some(offset) {
                state.fail_once_at = None;
                return Err(RemoteSourceError::Unavailable);
            }
            let start = usize::try_from(offset).map_err(|_| RemoteSourceError::InvalidResponse)?;
            let end = start
                .checked_add(max_bytes as usize)
                .ok_or(RemoteSourceError::InvalidResponse)?;
            state
                .content
                .get(start..end)
                .map(<[u8]>::to_vec)
                .ok_or(RemoteSourceError::InvalidResponse)
        }
    }

    fn fixture() -> (
        PathBuf,
        FileAccessScope,
        ControlledFileRegistry,
        RemoteDownloadRequest,
        Vec<u8>,
    ) {
        let root = std::env::temp_dir().join(format!(
            "yichen-remote-transfer-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        let root = root.canonicalize().expect("canonical root");
        let scope = FileAccessScope::new("person-01".to_owned(), Some("workspace-01".to_owned()))
            .expect("scope");
        let registry = ControlledFileRegistry::default();
        let root_id = registry
            .register_root(TrustedAllowedRootRegistration {
                scope: scope.clone(),
                kind: FileReferenceRootKind::TransferStaging,
                path: root.clone(),
                access: AllowedRootAccess::ReadWrite,
            })
            .expect("register root");
        let target = registry
            .issue_new_file_target(
                &root_id,
                Path::new("download.bin"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("target reference");
        let content = vec![0x41; TRANSFER_CHUNK_BYTES as usize * 2 + 13];
        (
            root,
            scope,
            registry,
            RemoteDownloadRequest {
                transfer_id: "transfer-remote-01".to_owned(),
                source_workspace_id: "workspace-remote".to_owned(),
                source_object_id: "object-01".to_owned(),
                target_reference_id: target.reference_id,
            },
            content,
        )
    }

    #[test]
    fn network_interruption_resumes_from_the_last_durable_chunk() {
        let (root, scope, registry, request, content) = fixture();
        let source = MockRemoteSource::new(content.clone(), Some(u64::from(TRANSFER_CHUNK_BYTES)));
        let mut persisted = None;
        let interrupted = download_remote_file(
            &registry,
            &scope,
            &request,
            &source,
            None,
            2,
            |_, checkpoint| {
                persisted = Some(checkpoint.clone());
                Ok(true)
            },
        )
        .expect("interrupted download");
        let checkpoint = match interrupted {
            RemoteDownloadOutcome::Interrupted(checkpoint) => checkpoint,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(checkpoint.completed_bytes, u64::from(TRANSFER_CHUNK_BYTES));
        assert_eq!(persisted, Some(checkpoint.clone()));
        assert!(!root.join("download.bin").exists());
        let partial = fs::read_dir(&root)
            .expect("entries")
            .map(|entry| entry.expect("entry").path())
            .find(|path| path.to_string_lossy().ends_with(".partial"))
            .expect("partial file");
        OpenOptions::new()
            .append(true)
            .open(partial)
            .expect("open partial")
            .write_all(b"uncommitted tail")
            .expect("append uncommitted tail");

        let completed = download_remote_file(
            &registry,
            &scope,
            &request,
            &source,
            Some(checkpoint),
            3,
            |_, checkpoint| {
                persisted = Some(checkpoint.clone());
                Ok(true)
            },
        )
        .expect("resumed download");
        assert_eq!(
            completed,
            RemoteDownloadOutcome::Completed {
                size_bytes: content.len() as u64
            }
        );
        assert_eq!(
            fs::read(root.join("download.bin")).expect("target"),
            content
        );
        assert_eq!(
            source.offsets(),
            vec![
                0,
                u64::from(TRANSFER_CHUNK_BYTES),
                u64::from(TRANSFER_CHUNK_BYTES),
                u64::from(TRANSFER_CHUNK_BYTES) * 2,
            ]
        );
        assert_no_partial_files(&root);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn changed_source_invalidates_checkpoint_and_removes_partial_file() {
        let (root, scope, registry, request, content) = fixture();
        let source = MockRemoteSource::new(content, Some(u64::from(TRANSFER_CHUNK_BYTES)));
        let interrupted =
            download_remote_file(&registry, &scope, &request, &source, None, 2, |_, _| {
                Ok(true)
            })
            .expect("interrupted download");
        let checkpoint = match interrupted {
            RemoteDownloadOutcome::Interrupted(checkpoint) => checkpoint,
            other => panic!("unexpected outcome: {other:?}"),
        };
        source.change_version();
        let error = download_remote_file(
            &registry,
            &scope,
            &request,
            &source,
            Some(checkpoint),
            3,
            |_, _| Ok(true),
        )
        .expect_err("changed source");
        assert_eq!(error.kind(), TransferErrorKind::SourceChanged);
        assert!(!root.join("download.bin").exists());
        assert_no_partial_files(&root);
        fs::remove_dir_all(root).expect("cleanup");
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
