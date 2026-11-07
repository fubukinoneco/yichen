//! Original-file sessions, separate from native notebook storage.
//! No path DTO, check-then-rename CAS, or platform fallback is exposed here.
use crate::{ControlledFileRegistry, FileAccessScope};
use std::{path::Path, sync::Arc};
use yichen_contracts::*;

#[derive(Clone, PartialEq, Eq)]
pub struct SourceSessionAuthority {
    file_scope: FileAccessScope,
    workspace_id: String,
    authentication_epoch: String,
}
impl SourceSessionAuthority {
    pub fn new(
        file_scope: FileAccessScope,
        workspace_id: String,
        authentication_epoch: String,
    ) -> Result<Self, NotebookSourceFailure> {
        crate::validate_identifier(&workspace_id)
            .map_err(|_| NotebookSourceFailure::InvalidRequest)?;
        crate::validate_identifier(&authentication_epoch)
            .map_err(|_| NotebookSourceFailure::InvalidRequest)?;
        if file_scope
            .workspace_id()
            .is_some_and(|workspace| workspace != workspace_id)
        {
            return Err(NotebookSourceFailure::PermissionDenied);
        }
        Ok(Self {
            file_scope,
            workspace_id,
            authentication_epoch,
        })
    }
}
impl std::fmt::Debug for SourceSessionAuthority {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SourceSessionAuthority([REDACTED])")
    }
}

/// The host holds its current authenticated admission guard *around* each
/// bounded native effect, not merely around a preceding permission check.
/// Recovery of an already-started effect retains the exact original handle.
pub trait SourceCommitGate {
    fn run(
        &mut self,
        effect: &mut dyn FnMut() -> Result<(), NotebookSourceFailure>,
    ) -> Result<(), NotebookSourceFailure>;
}

#[cfg(windows)]
#[path = "source_session/windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::SourceSessionService;

#[cfg(not(windows))]
pub struct SourceSessionService;
#[cfg(not(windows))]
impl SourceSessionService {
    pub fn new(_: Arc<ControlledFileRegistry>, _: &Path) -> Result<Self, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn open(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceOpenRequest,
        _: u64,
    ) -> Result<NotebookSourceOpenResult, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn validate_opened_binding(
        &self,
        _: &SourceSessionAuthority,
        _: &str,
        _: &NotebookSourceOpenRequest,
        _: u64,
    ) -> Result<NotebookSourceOpenResult, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn read(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceReadRequest,
        _: u64,
    ) -> Result<NotebookSourceReadResult, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn save_begin(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceSaveBeginRequest,
        _: u64,
    ) -> Result<NotebookSourceSaveReceipt, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn save_chunk(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceSaveChunkRequest,
        _: u64,
    ) -> Result<NotebookSourceSaveReceipt, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn save_commit(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceSaveCommitRequest,
        _: &mut impl SourceCommitGate,
    ) -> Result<NotebookSourceSaveReceipt, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn save_status(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceSaveStatusRequest,
    ) -> Result<NotebookSourceSaveReceipt, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
    pub fn close(
        &self,
        _: &SourceSessionAuthority,
        _: &NotebookSourceCloseRequest,
    ) -> Result<NotebookSourceCloseResult, NotebookSourceFailure> {
        Err(NotebookSourceFailure::UnsupportedPlatform)
    }
}

#[cfg(all(test, windows))]
#[path = "source_session/tests.rs"]
mod tests;
