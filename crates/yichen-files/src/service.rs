use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use getrandom::fill;
use yichen_contracts::{
    FILE_DIRECT_MAX_BYTES, FileCopyRequest, FileMetadata, FileMoveRequest, FileOperationResult,
    FilePreview, FilePreviewKind, FilePreviewRequest, FileReadChunk, FileReadRequest,
    FileReferenceCapability, FileReferenceKind, FileWriteRequest,
};

use crate::{ControlledFileRegistry, FileAccessScope, FileError};

const MAX_DIRECT_ENTRIES: u64 = 4_096;
const MAX_DIRECT_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileServiceErrorKind {
    InvalidRequest,
    ReferenceRejected,
    NotAFile,
    KindMismatch,
    DirectOperationTooLarge,
    UnsupportedFilesystemEntry,
    IoFailure,
    AtomicCommitFailed,
}

pub struct FileServiceError {
    kind: FileServiceErrorKind,
}

impl FileServiceError {
    const fn new(kind: FileServiceErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> FileServiceErrorKind {
        self.kind
    }
}

impl From<FileError> for FileServiceError {
    fn from(_: FileError) -> Self {
        Self::new(FileServiceErrorKind::ReferenceRejected)
    }
}

impl fmt::Debug for FileServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileServiceError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for FileServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen file service error: {:?}", self.kind)
    }
}

impl std::error::Error for FileServiceError {}

pub struct FileService<'a> {
    registry: &'a ControlledFileRegistry,
}

impl<'a> FileService<'a> {
    #[must_use]
    pub const fn new(registry: &'a ControlledFileRegistry) -> Self {
        Self { registry }
    }

    pub fn metadata(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileMetadata, FileServiceError> {
        let resolved = self.registry.resolve(
            reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )?;
        metadata_for(reference_id, resolved.as_path(), resolved.kind())
    }

    pub fn read(
        &self,
        request: &FileReadRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileReadChunk, FileServiceError> {
        request
            .validate()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
        let resolved = self.registry.resolve(
            &request.reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )?;
        if resolved.kind() != FileReferenceKind::File {
            return Err(FileServiceError::new(FileServiceErrorKind::NotAFile));
        }
        let mut file = File::open(resolved.as_path())
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        let length = file
            .metadata()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?
            .len();
        if request.offset > length {
            return Err(FileServiceError::new(FileServiceErrorKind::InvalidRequest));
        }
        file.seek(SeekFrom::Start(request.offset))
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        let mut bytes = vec![0_u8; request.max_bytes as usize];
        let read = file
            .read(&mut bytes)
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        bytes.truncate(read);
        let end = request.offset.saturating_add(read as u64);
        Ok(FileReadChunk {
            reference_id: request.reference_id.clone(),
            offset: request.offset,
            bytes,
            end_of_file: end >= length,
        })
    }

    pub fn preview(
        &self,
        request: &FilePreviewRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FilePreview, FileServiceError> {
        request
            .validate()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
        let metadata = self.metadata(&request.reference_id, scope, now_unix_ms)?;
        if metadata.kind != FileReferenceKind::File {
            return validated_preview(FilePreview {
                metadata,
                kind: FilePreviewKind::Unsupported,
                text: None,
                bytes: Vec::new(),
                media_type: None,
                truncated: false,
            });
        }
        let resolved = self.registry.resolve(
            &request.reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )?;
        let extension = resolved
            .as_path()
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase);
        if let Some(media_type) = metadata_only_media_type(extension.as_deref()) {
            return validated_preview(FilePreview {
                metadata,
                kind: FilePreviewKind::MediaMetadata,
                text: None,
                bytes: Vec::new(),
                media_type: Some(media_type.to_owned()),
                truncated: false,
            });
        }
        let chunk = self.read(
            &FileReadRequest {
                reference_id: request.reference_id.clone(),
                offset: 0,
                max_bytes: request.max_bytes,
            },
            scope,
            now_unix_ms,
        )?;
        let truncated = !chunk.end_of_file;
        if let Some(media_type) = image_media_type(extension.as_deref()) {
            if truncated {
                return validated_preview(FilePreview {
                    metadata,
                    kind: FilePreviewKind::MediaMetadata,
                    text: None,
                    bytes: Vec::new(),
                    media_type: Some(media_type.to_owned()),
                    truncated: true,
                });
            }
            return validated_preview(FilePreview {
                metadata,
                kind: FilePreviewKind::Image,
                text: None,
                bytes: chunk.bytes,
                media_type: Some(media_type.to_owned()),
                truncated: false,
            });
        }
        match decode_text_preview(&chunk.bytes, truncated) {
            Some(text) => validated_preview(FilePreview {
                metadata,
                kind: FilePreviewKind::Text,
                text: Some(text),
                bytes: Vec::new(),
                media_type: Some("text/plain".to_owned()),
                truncated,
            }),
            None => validated_preview(FilePreview {
                metadata,
                kind: FilePreviewKind::Unsupported,
                text: None,
                bytes: Vec::new(),
                media_type: None,
                truncated,
            }),
        }
    }

    pub fn write(
        &self,
        request: &FileWriteRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileOperationResult, FileServiceError> {
        request
            .validate()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
        let target = self.registry.resolve(
            &request.target_reference_id,
            scope,
            FileReferenceCapability::Create,
            now_unix_ms,
        )?;
        if target.kind() != FileReferenceKind::File {
            return Err(FileServiceError::new(FileServiceErrorKind::NotAFile));
        }
        atomic_write(target.as_path(), &request.bytes)?;
        self.committed_result(&request.target_reference_id, scope, now_unix_ms)
    }

    /// Overwrites an existing file through a reference that carries the
    /// `Write` capability (as opposed to `write`, which requires `Create` for
    /// new save targets). The target must resolve to an existing file; the
    /// write is atomic and never creates, renames or moves paths.
    pub fn write_existing(
        &self,
        request: &FileWriteRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileOperationResult, FileServiceError> {
        request
            .validate()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
        let target = self.registry.resolve(
            &request.target_reference_id,
            scope,
            FileReferenceCapability::Write,
            now_unix_ms,
        )?;
        if target.kind() != FileReferenceKind::File {
            return Err(FileServiceError::new(FileServiceErrorKind::NotAFile));
        }
        atomic_write(target.as_path(), &request.bytes)?;
        self.existing_result(&request.target_reference_id, scope, now_unix_ms)
    }

    pub fn copy(
        &self,
        request: &FileCopyRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileOperationResult, FileServiceError> {
        request
            .validate()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
        let source = self.registry.resolve(
            &request.source_reference_id,
            scope,
            FileReferenceCapability::Read,
            now_unix_ms,
        )?;
        let target = self.registry.resolve(
            &request.target_reference_id,
            scope,
            FileReferenceCapability::Create,
            now_unix_ms,
        )?;
        if source.kind() != target.kind() {
            return Err(FileServiceError::new(FileServiceErrorKind::KindMismatch));
        }
        if source.kind() == FileReferenceKind::Directory
            && target.as_path().starts_with(source.as_path())
        {
            return Err(FileServiceError::new(FileServiceErrorKind::InvalidRequest));
        }
        atomic_copy(source.as_path(), target.as_path(), source.kind())?;
        self.committed_result(&request.target_reference_id, scope, now_unix_ms)
    }

    pub fn move_entry(
        &self,
        request: &FileMoveRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileOperationResult, FileServiceError> {
        request
            .validate()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
        let source = self.registry.resolve(
            &request.source_reference_id,
            scope,
            FileReferenceCapability::Write,
            now_unix_ms,
        )?;
        let target = self.registry.resolve(
            &request.target_reference_id,
            scope,
            FileReferenceCapability::Create,
            now_unix_ms,
        )?;
        if source.kind() != target.kind() {
            return Err(FileServiceError::new(FileServiceErrorKind::KindMismatch));
        }
        if source.kind() == FileReferenceKind::Directory
            && target.as_path().starts_with(source.as_path())
        {
            return Err(FileServiceError::new(FileServiceErrorKind::InvalidRequest));
        }
        fs::rename(source.as_path(), target.as_path())
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::AtomicCommitFailed))?;
        let result = self.committed_result(&request.target_reference_id, scope, now_unix_ms)?;
        self.registry
            .revoke_reference(&request.source_reference_id)?;
        Ok(result)
    }

    fn committed_result(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileOperationResult, FileServiceError> {
        let target = self
            .registry
            .commit_created(reference_id, scope, now_unix_ms)?;
        let metadata = self.metadata(reference_id, scope, now_unix_ms)?;
        Ok(FileOperationResult { target, metadata })
    }

    fn existing_result(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileOperationResult, FileServiceError> {
        let target = self
            .registry
            .refresh_existing(reference_id, scope, now_unix_ms)?;
        let metadata = self.metadata(reference_id, scope, now_unix_ms)?;
        Ok(FileOperationResult { target, metadata })
    }
}

fn metadata_for(
    reference_id: &str,
    path: &Path,
    kind: FileReferenceKind,
) -> Result<FileMetadata, FileServiceError> {
    let metadata =
        fs::metadata(path).map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
    let modified_at_unix_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok());
    let result = FileMetadata {
        reference_id: reference_id.to_owned(),
        kind,
        size_bytes: if kind == FileReferenceKind::File {
            metadata.len()
        } else {
            0
        },
        modified_at_unix_ms,
    };
    result
        .validate()
        .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
    Ok(result)
}

fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), FileServiceError> {
    let temporary = temporary_sibling(target)?;
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        drop(file);
        fs::rename(&temporary, target)
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::AtomicCommitFailed))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn atomic_copy(
    source: &Path,
    target: &Path,
    kind: FileReferenceKind,
) -> Result<(), FileServiceError> {
    let temporary = temporary_sibling(target)?;
    let mut budget = CopyBudget::default();
    let result = (|| {
        copy_entry(source, &temporary, kind, 0, &mut budget)?;
        fs::rename(&temporary, target)
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::AtomicCommitFailed))
    })();
    if result.is_err() {
        let _ = if kind == FileReferenceKind::Directory {
            fs::remove_dir_all(&temporary)
        } else {
            fs::remove_file(&temporary)
        };
    }
    result
}

#[derive(Default)]
struct CopyBudget {
    entries: u64,
    bytes: u64,
}

fn copy_entry(
    source: &Path,
    target: &Path,
    expected_kind: FileReferenceKind,
    depth: usize,
    budget: &mut CopyBudget,
) -> Result<(), FileServiceError> {
    if depth > MAX_DIRECT_DEPTH {
        return Err(FileServiceError::new(
            FileServiceErrorKind::DirectOperationTooLarge,
        ));
    }
    let metadata = fs::symlink_metadata(source)
        .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
    if metadata.file_type().is_symlink() {
        return Err(FileServiceError::new(
            FileServiceErrorKind::UnsupportedFilesystemEntry,
        ));
    }
    budget.entries = budget.entries.saturating_add(1);
    if budget.entries > MAX_DIRECT_ENTRIES {
        return Err(FileServiceError::new(
            FileServiceErrorKind::DirectOperationTooLarge,
        ));
    }
    if metadata.is_file() {
        if expected_kind != FileReferenceKind::File {
            return Err(FileServiceError::new(FileServiceErrorKind::KindMismatch));
        }
        budget.bytes = budget.bytes.saturating_add(metadata.len());
        if budget.bytes > FILE_DIRECT_MAX_BYTES {
            return Err(FileServiceError::new(
                FileServiceErrorKind::DirectOperationTooLarge,
            ));
        }
        let copied = fs::copy(source, target)
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        if copied != metadata.len() {
            return Err(FileServiceError::new(FileServiceErrorKind::IoFailure));
        }
        OpenOptions::new()
            .write(true)
            .open(target)
            .and_then(|file| file.sync_all())
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        return Ok(());
    }
    if !metadata.is_dir() || expected_kind != FileReferenceKind::Directory {
        return Err(FileServiceError::new(
            FileServiceErrorKind::UnsupportedFilesystemEntry,
        ));
    }
    fs::create_dir(target).map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
    let entries =
        fs::read_dir(source).map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
    for entry in entries {
        let entry = entry.map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        let child_source = entry.path();
        let child_target = target.join(entry.file_name());
        let child_metadata = entry
            .file_type()
            .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        let child_kind = if child_metadata.is_file() {
            FileReferenceKind::File
        } else if child_metadata.is_dir() {
            FileReferenceKind::Directory
        } else {
            return Err(FileServiceError::new(
                FileServiceErrorKind::UnsupportedFilesystemEntry,
            ));
        };
        copy_entry(&child_source, &child_target, child_kind, depth + 1, budget)?;
    }
    Ok(())
}

fn temporary_sibling(target: &Path) -> Result<PathBuf, FileServiceError> {
    let parent = target
        .parent()
        .ok_or_else(|| FileServiceError::new(FileServiceErrorKind::InvalidRequest))?;
    for _ in 0..8 {
        let mut random = [0_u8; 12];
        fill(&mut random).map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
        let suffix = random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let candidate = parent.join(format!(".yichen-file-{suffix}.tmp"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(FileServiceError::new(FileServiceErrorKind::IoFailure))
}

fn decode_text_preview(bytes: &[u8], truncated: bool) -> Option<String> {
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_owned()),
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()])
                .ok()
                .map(str::to_owned)
        }
        Err(_) => None,
    }
}

fn image_media_type(extension: Option<&str>) -> Option<&'static str> {
    match extension {
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("png") => Some("image/png"),
        Some("gif") => Some("image/gif"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

fn metadata_only_media_type(extension: Option<&str>) -> Option<&'static str> {
    match extension {
        Some("pdf") => Some("application/pdf"),
        Some("mp3") => Some("audio/mpeg"),
        Some("wav") => Some("audio/wav"),
        Some("flac") => Some("audio/flac"),
        Some("mp4") => Some("video/mp4"),
        Some("mkv") => Some("video/x-matroska"),
        _ => None,
    }
}

fn validated_preview(preview: FilePreview) -> Result<FilePreview, FileServiceError> {
    preview
        .validate()
        .map_err(|_| FileServiceError::new(FileServiceErrorKind::IoFailure))?;
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        FileCopyRequest, FileMoveRequest, FileReferenceRootKind, FileWriteRequest,
    };

    use super::*;
    use crate::{AllowedRootAccess, FileReferenceLifetime, TrustedAllowedRootRegistration};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn fixture() -> (PathBuf, FileAccessScope, ControlledFileRegistry, String) {
        let root = std::env::temp_dir().join(format!(
            "yichen-file-service-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("source.txt"), "易辰 file service").expect("source");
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
        (root, scope, registry, root_id)
    }

    #[test]
    fn atomic_write_read_and_preview_use_only_references() {
        let (root, scope, registry, root_id) = fixture();
        let target = registry
            .issue_new_file_target(
                &root_id,
                Path::new("written.txt"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("target");
        let service = FileService::new(&registry);
        let written = service
            .write(
                &FileWriteRequest {
                    target_reference_id: target.reference_id.clone(),
                    bytes: b"written body".to_vec(),
                },
                &scope,
                2,
            )
            .expect("write");
        assert_eq!(written.metadata.size_bytes, 12);
        let read = service
            .read(
                &FileReadRequest {
                    reference_id: target.reference_id.clone(),
                    offset: 0,
                    max_bytes: 64,
                },
                &scope,
                3,
            )
            .expect("read");
        assert_eq!(read.bytes, b"written body");
        assert!(read.end_of_file);
        let preview = service
            .preview(
                &FilePreviewRequest {
                    reference_id: target.reference_id,
                    max_bytes: 64,
                },
                &scope,
                3,
            )
            .expect("preview");
        assert_eq!(preview.kind, FilePreviewKind::Text);
        assert_eq!(preview.text.as_deref(), Some("written body"));
        assert!(fs::read_dir(&root).expect("read root").all(|entry| {
            !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".yichen-file-")
        }));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn overwrite_existing_preserves_reference_and_refreshes_metadata() {
        let (root, scope, registry, root_id) = fixture();
        let existing = registry
            .issue_existing(
                &root_id,
                Path::new("source.txt"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("existing reference");
        let service = FileService::new(&registry);
        let written = service
            .write_existing(
                &FileWriteRequest {
                    target_reference_id: existing.reference_id.clone(),
                    bytes: b"replacement".to_vec(),
                },
                &scope,
                2,
            )
            .expect("overwrite existing");

        assert_eq!(written.target.reference_id, existing.reference_id);
        assert_eq!(written.metadata.size_bytes, 11);
        assert_eq!(
            fs::read(root.join("source.txt")).expect("body"),
            b"replacement"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn image_and_media_previews_are_bounded_by_type() {
        let (root, scope, registry, root_id) = fixture();
        fs::write(root.join("cover.png"), b"png-bytes").expect("image");
        fs::write(root.join("paper.pdf"), vec![7_u8; 1_024]).expect("pdf");
        let image = registry
            .issue_existing(
                &root_id,
                Path::new("cover.png"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("image reference");
        let document = registry
            .issue_existing(
                &root_id,
                Path::new("paper.pdf"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("document reference");
        let service = FileService::new(&registry);
        let preview = service
            .preview(
                &FilePreviewRequest {
                    reference_id: image.reference_id,
                    max_bytes: 64,
                },
                &scope,
                2,
            )
            .expect("image preview");
        assert_eq!(preview.kind, FilePreviewKind::Image);
        assert_eq!(preview.media_type.as_deref(), Some("image/png"));
        assert_eq!(preview.bytes, b"png-bytes");
        let preview = service
            .preview(
                &FilePreviewRequest {
                    reference_id: document.reference_id,
                    max_bytes: 16,
                },
                &scope,
                2,
            )
            .expect("document metadata");
        assert_eq!(preview.kind, FilePreviewKind::MediaMetadata);
        assert_eq!(preview.media_type.as_deref(), Some("application/pdf"));
        assert!(preview.bytes.is_empty());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn copy_and_move_commit_targets_without_overwriting() {
        let (root, scope, registry, root_id) = fixture();
        let source = registry
            .issue_existing(
                &root_id,
                Path::new("source.txt"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("source");
        let copy_target = registry
            .issue_new_file_target(
                &root_id,
                Path::new("copy.txt"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("copy target");
        let service = FileService::new(&registry);
        service
            .copy(
                &FileCopyRequest {
                    source_reference_id: source.reference_id.clone(),
                    target_reference_id: copy_target.reference_id.clone(),
                },
                &scope,
                2,
            )
            .expect("copy");
        assert_eq!(
            fs::read(root.join("copy.txt")).expect("copy bytes"),
            fs::read(root.join("source.txt")).expect("source bytes")
        );

        let move_target = registry
            .issue_new_file_target(
                &root_id,
                Path::new("moved.txt"),
                FileReferenceLifetime::Persistent,
                2,
            )
            .expect("move target");
        service
            .move_entry(
                &FileMoveRequest {
                    source_reference_id: copy_target.reference_id,
                    target_reference_id: move_target.reference_id,
                },
                &scope,
                3,
            )
            .expect("move");
        assert!(!root.join("copy.txt").exists());
        assert!(root.join("moved.txt").exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn bounded_directory_copy_commits_only_after_the_tree_is_complete() {
        let (root, scope, registry, root_id) = fixture();
        fs::create_dir(root.join("folder")).expect("folder");
        fs::write(root.join("folder/nested.txt"), b"nested").expect("nested");
        let source = registry
            .issue_existing(
                &root_id,
                Path::new("folder"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("source");
        let target = registry
            .issue_new_target(
                &root_id,
                Path::new("folder-copy"),
                FileReferenceKind::Directory,
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("target");
        let service = FileService::new(&registry);
        let result = service
            .copy(
                &FileCopyRequest {
                    source_reference_id: source.reference_id,
                    target_reference_id: target.reference_id,
                },
                &scope,
                2,
            )
            .expect("copy directory");
        assert_eq!(result.target.kind, FileReferenceKind::Directory);
        assert_eq!(
            fs::read(root.join("folder-copy/nested.txt")).expect("copied nested"),
            b"nested"
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
