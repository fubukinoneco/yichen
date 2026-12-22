#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use getrandom::fill;
use yichen_contracts::{
    FileReference, FileReferenceCapability, FileReferenceKind, FileReferenceRootKind,
};

pub mod local_save;
pub mod staged_publication;
pub mod resource_save;
pub mod media_range;
pub mod source_session;
pub mod exact_local_read;
mod service;

pub use service::{FileService, FileServiceError, FileServiceErrorKind};

const MAX_ROOTS: usize = 512;
const MAX_REFERENCES: usize = 8_192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileAccessScope {
    person_id: String,
    workspace_id: Option<String>,
}

impl FileAccessScope {
    pub fn new(person_id: String, workspace_id: Option<String>) -> Result<Self, FileError> {
        validate_identifier(&person_id)?;
        if let Some(workspace_id) = &workspace_id {
            validate_identifier(workspace_id)?;
        }
        Ok(Self {
            person_id,
            workspace_id,
        })
    }

    #[must_use]
    pub fn person_id(&self) -> &str {
        &self.person_id
    }

    #[must_use]
    pub fn workspace_id(&self) -> Option<&str> {
        self.workspace_id.as_deref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllowedRootAccess {
    ReadOnly,
    ReadWrite,
}

pub struct TrustedAllowedRootRegistration {
    pub scope: FileAccessScope,
    pub kind: FileReferenceRootKind,
    pub path: PathBuf,
    pub access: AllowedRootAccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileReferenceLifetime {
    Session { expires_at_unix_ms: u64 },
    Persistent,
}

impl FileReferenceLifetime {
    fn expires_at(self, now_unix_ms: u64) -> Result<Option<u64>, FileError> {
        match self {
            Self::Session { expires_at_unix_ms } if expires_at_unix_ms > now_unix_ms => {
                Ok(Some(expires_at_unix_ms))
            }
            Self::Persistent => Ok(None),
            Self::Session { .. } => Err(FileError::new(FileErrorKind::InvalidLifetime)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileErrorKind {
    InvalidScope,
    InvalidRoot,
    InvalidRelativePath,
    ReservedWindowsName,
    RootCapacityReached,
    ReferenceCapacityReached,
    RootNotFound,
    ReferenceNotFound,
    ScopeMismatch,
    ReferenceExpired,
    AccessDenied,
    PathEscapesRoot,
    PathNotFound,
    PathAlreadyExists,
    KindChanged,
    InvalidLifetime,
    RandomUnavailable,
    StateUnavailable,
}

pub struct FileError {
    kind: FileErrorKind,
}

impl FileError {
    const fn new(kind: FileErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> FileErrorKind {
        self.kind
    }
}

impl fmt::Debug for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen controlled file error: {:?}", self.kind)
    }
}

impl std::error::Error for FileError {}

pub struct ResolvedFilePath {
    path: PathBuf,
    kind: FileReferenceKind,
}

impl ResolvedFilePath {
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub const fn kind(&self) -> FileReferenceKind {
        self.kind
    }
}

impl fmt::Debug for ResolvedFilePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedFilePath")
            .field("kind", &self.kind)
            .field("path", &"[REDACTED]")
            .finish()
    }
}

struct AllowedRootRecord {
    scope: FileAccessScope,
    kind: FileReferenceRootKind,
    path: PathBuf,
    access: AllowedRootAccess,
}

struct FileReferenceRecord {
    scope: FileAccessScope,
    root_id: String,
    relative_path: PathBuf,
    kind: FileReferenceKind,
    capabilities: Vec<FileReferenceCapability>,
    expires_at_unix_ms: Option<u64>,
    prospective: bool,
}

#[derive(Default)]
struct RegistryState {
    roots: HashMap<String, AllowedRootRecord>,
    references: HashMap<String, FileReferenceRecord>,
}

#[derive(Default)]
pub struct ControlledFileRegistry {
    state: Mutex<RegistryState>,
}

/// A native Save As selection used within one synchronous operation. Windows
/// retains the dialog qualification outside the shared registry.
pub struct ScopedUserSaveTarget<'a> {
    registry: &'a ControlledFileRegistry,
    reference: FileReference,
    #[cfg(windows)]
    selection: local_save::LocalSaveTarget,
}

impl ScopedUserSaveTarget<'_> {
    pub fn reference(&self) -> &FileReference {
        &self.reference
    }

    pub fn registry(&self) -> &ControlledFileRegistry {
        self.registry
    }

    #[cfg(windows)]
    pub fn create_target(&self) -> Option<&staged_publication::NewFileTarget> {
        self.selection.new_target()
    }

    #[cfg(windows)]
    pub fn selected_target(&self) -> &local_save::LocalSaveTarget {
        &self.selection
    }
}

impl Drop for ScopedUserSaveTarget<'_> {
    fn drop(&mut self) {
        let _ = self.registry.revoke_reference(&self.reference.reference_id);
    }
}

impl ControlledFileRegistry {
    pub fn register_root(
        &self,
        registration: TrustedAllowedRootRegistration,
    ) -> Result<String, FileError> {
        if registration.kind == FileReferenceRootKind::UserSelection
            || !registration.path.is_absolute()
            || contains_parent_component(&registration.path)
        {
            return Err(FileError::new(FileErrorKind::InvalidRoot));
        }
        let canonical = registration
            .path
            .canonicalize()
            .map_err(|_| FileError::new(FileErrorKind::InvalidRoot))?;
        if !canonical.is_dir() {
            return Err(FileError::new(FileErrorKind::InvalidRoot));
        }
        let mut state = self.state()?;
        if state.roots.len() >= MAX_ROOTS {
            return Err(FileError::new(FileErrorKind::RootCapacityReached));
        }
        if state.roots.values().any(|root| {
            root.scope == registration.scope
                && root.kind == registration.kind
                && root.path == canonical
        }) {
            return Err(FileError::new(FileErrorKind::InvalidRoot));
        }
        let root_id = unique_id("file-root", |candidate| state.roots.contains_key(candidate))?;
        state.roots.insert(
            root_id.clone(),
            AllowedRootRecord {
                scope: registration.scope,
                kind: registration.kind,
                path: canonical,
                access: registration.access,
            },
        );
        Ok(root_id)
    }

    pub fn register_user_selection(
        &self,
        scope: FileAccessScope,
        selected_path: &Path,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        let selected_paths = [selected_path.to_path_buf()];
        let mut references =
            self.register_user_selections(scope, &selected_paths, now_unix_ms, expires_at_unix_ms)?;
        references
            .pop()
            .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))
    }

    pub fn register_user_selections(
        &self,
        scope: FileAccessScope,
        selected_paths: &[PathBuf],
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<Vec<FileReference>, FileError> {
        if selected_paths.is_empty() || selected_paths.len() > 64 {
            return Err(FileError::new(FileErrorKind::InvalidRoot));
        }
        let expires_at =
            FileReferenceLifetime::Session { expires_at_unix_ms }.expires_at(now_unix_ms)?;
        let mut seen = HashSet::new();
        let mut selected = Vec::with_capacity(selected_paths.len());
        for selected_path in selected_paths {
            if !selected_path.is_absolute() || contains_parent_component(selected_path) {
                return Err(FileError::new(FileErrorKind::InvalidRoot));
            }
            let canonical = selected_path
                .canonicalize()
                .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
            if !seen.insert(canonical.clone()) {
                return Err(FileError::new(FileErrorKind::InvalidRoot));
            }
            let metadata = canonical
                .metadata()
                .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
            let (root_path, relative_path, kind) = if metadata.is_file() {
                let parent = canonical
                    .parent()
                    .ok_or_else(|| FileError::new(FileErrorKind::InvalidRoot))?;
                let name = canonical
                    .file_name()
                    .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?;
                (
                    parent.to_path_buf(),
                    PathBuf::from(name),
                    FileReferenceKind::File,
                )
            } else if metadata.is_dir() {
                (
                    canonical.clone(),
                    PathBuf::new(),
                    FileReferenceKind::Directory,
                )
            } else {
                return Err(FileError::new(FileErrorKind::InvalidRoot));
            };
            selected.push((canonical, root_path, relative_path, kind));
        }

        let mut state = self.state()?;
        if state.roots.len().saturating_add(selected.len()) > MAX_ROOTS {
            return Err(FileError::new(FileErrorKind::RootCapacityReached));
        }
        if state.references.len().saturating_add(selected.len()) > MAX_REFERENCES {
            return Err(FileError::new(FileErrorKind::ReferenceCapacityReached));
        }
        let mut reserved_roots = HashSet::new();
        let mut reserved_references = HashSet::new();
        let mut prepared = Vec::with_capacity(selected.len());
        for (canonical, root_path, relative_path, kind) in selected {
            let root_id = unique_id("file-root", |candidate| {
                state.roots.contains_key(candidate) || reserved_roots.contains(candidate)
            })?;
            reserved_roots.insert(root_id.clone());
            let reference_id = unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate) || reserved_references.contains(candidate)
            })?;
            reserved_references.insert(reference_id.clone());
            let capabilities = capabilities(kind, AllowedRootAccess::ReadOnly, false);
            let public = public_reference(
                reference_id,
                display_name(&canonical),
                kind,
                FileReferenceRootKind::UserSelection,
                capabilities.clone(),
                expires_at,
            )?;
            prepared.push((
                public,
                root_id,
                root_path,
                relative_path,
                kind,
                capabilities,
            ));
        }
        let mut public_references = Vec::with_capacity(prepared.len());
        for (public, root_id, root_path, relative_path, kind, capabilities) in prepared {
            state.roots.insert(
                root_id.clone(),
                AllowedRootRecord {
                    scope: scope.clone(),
                    kind: FileReferenceRootKind::UserSelection,
                    path: root_path,
                    access: AllowedRootAccess::ReadOnly,
                },
            );
            state.references.insert(
                public.reference_id.clone(),
                FileReferenceRecord {
                    scope: scope.clone(),
                    root_id,
                    relative_path,
                    kind,
                    capabilities,
                    expires_at_unix_ms: expires_at,
                    prospective: false,
                },
            );
            public_references.push(public);
        }
        Ok(public_references)
    }

    /// Registers one file target returned by an explicit system save dialog.
    ///
    /// New targets receive create capability; an explicitly confirmed existing file
    /// receives write capability. Callers still commit through the transfer service.
    pub fn register_user_save_target(
        &self,
        scope: FileAccessScope,
        target_path: &Path,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        self.register_user_save_target_with(scope, target_path, now_unix_ms, expires_at_unix_ms,
            |_| Ok(()))
    }

    pub fn register_scoped_user_save_target(
        &self,
        scope: FileAccessScope,
        target_path: &Path,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<ScopedUserSaveTarget<'_>, FileError> {
        #[cfg(windows)]
        {
            let selection = local_save::LocalSaveTarget::create_only(target_path.to_owned())
                .map_err(|_| FileError::new(FileErrorKind::InvalidRoot))?;
            self.register_qualified_user_save_target(scope, selection, now_unix_ms, expires_at_unix_ms)
        }
        #[cfg(not(windows))]
        {
            let reference = self.register_user_save_target_with(
                scope, target_path, now_unix_ms, expires_at_unix_ms, |_| Ok(()),
            )?;
            Ok(ScopedUserSaveTarget { registry: self, reference })
        }
    }

    /// Carries the original trusted host's dialog selection, including any
    /// bound create parent or explicit existing entity, through publication.
    #[cfg(windows)]
    pub fn register_qualified_user_save_target(
        &self,
        scope: FileAccessScope,
        selection: local_save::LocalSaveTarget,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<ScopedUserSaveTarget<'_>, FileError> {
        if !selection.can_register() {
            return Err(FileError::new(FileErrorKind::AccessDenied));
        }
        let reference = self.register_user_save_target_with(
            scope, selection.path(), now_unix_ms, expires_at_unix_ms, |prospective| {
                if prospective != selection.new_target().is_some() {
                    return Err(FileError::new(FileErrorKind::AccessDenied));
                }
                Ok(())
            },
        )?;
        Ok(ScopedUserSaveTarget { registry: self, reference, selection })
    }

    fn register_user_save_target_with(
        &self,
        scope: FileAccessScope,
        target_path: &Path,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
        qualify_mode: impl FnOnce(bool) -> Result<(), FileError>,
    ) -> Result<FileReference, FileError> {
        if !target_path.is_absolute() || contains_parent_component(target_path) {
            return Err(FileError::new(FileErrorKind::InvalidRoot));
        }
        let expires_at =
            FileReferenceLifetime::Session { expires_at_unix_ms }.expires_at(now_unix_ms)?;
        let parent = target_path
            .parent()
            .ok_or_else(|| FileError::new(FileErrorKind::InvalidRoot))?
            .canonicalize()
            .map_err(|_| FileError::new(FileErrorKind::InvalidRoot))?;
        if !parent.is_dir() {
            return Err(FileError::new(FileErrorKind::InvalidRoot));
        }
        let name = target_path
            .file_name()
            .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?;
        let relative_path = PathBuf::from(name);
        validate_relative_path(&relative_path, false)?;
        let resolved = parent.join(&relative_path);
        let prospective = !resolved.exists();
        qualify_mode(prospective)?;
        if !prospective {
            let canonical = resolved
                .canonicalize()
                .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
            if !canonical.starts_with(&parent) || !canonical.is_file() {
                return Err(FileError::new(FileErrorKind::PathEscapesRoot));
            }
        }

        let mut state = self.state()?;
        if state.roots.len() >= MAX_ROOTS {
            return Err(FileError::new(FileErrorKind::RootCapacityReached));
        }
        ensure_reference_capacity(&state)?;
        let root_id = unique_id("file-root", |candidate| state.roots.contains_key(candidate))?;
        let reference_id = unique_id("file-ref", |candidate| {
            state.references.contains_key(candidate)
        })?;
        let capabilities = capabilities(
            FileReferenceKind::File,
            AllowedRootAccess::ReadWrite,
            prospective,
        );
        let public = public_reference(
            reference_id.clone(),
            display_name(&resolved),
            FileReferenceKind::File,
            FileReferenceRootKind::UserSelection,
            capabilities.clone(),
            expires_at,
        )?;
        state.roots.insert(
            root_id.clone(),
            AllowedRootRecord {
                scope: scope.clone(),
                kind: FileReferenceRootKind::UserSelection,
                path: parent,
                access: AllowedRootAccess::ReadWrite,
            },
        );
        state.references.insert(
            reference_id,
            FileReferenceRecord {
                scope,
                root_id,
                relative_path,
                kind: FileReferenceKind::File,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective,
            },
        );
        Ok(public)
    }

    /// Retains an explicitly selected read-only directory for the current
    /// process session without widening its capabilities or exposing its path.
    pub fn retain_readonly_directory_reference(
        &self,
        directory_reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let (root_id, relative_path, capabilities) = {
            let source = state
                .references
                .get(directory_reference_id)
                .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
            if &source.scope != scope {
                return Err(FileError::new(FileErrorKind::ScopeMismatch));
            }
            if source
                .expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= now_unix_ms)
            {
                return Err(FileError::new(FileErrorKind::ReferenceExpired));
            }
            if source.kind != FileReferenceKind::Directory
                || source.prospective
                || !source.capabilities.contains(&FileReferenceCapability::Read)
                || !source
                    .capabilities
                    .contains(&FileReferenceCapability::Enumerate)
            {
                return Err(FileError::new(FileErrorKind::AccessDenied));
            }
            (
                source.root_id.clone(),
                source.relative_path.clone(),
                source.capabilities.clone(),
            )
        };
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let resolved = resolve_existing(root, &relative_path)?;
        if path_kind(&resolved)? != FileReferenceKind::Directory {
            return Err(FileError::new(FileErrorKind::KindChanged));
        }
        let reference_id = unique_id("file-ref", |candidate| {
            state.references.contains_key(candidate)
        })?;
        let public = public_reference(
            reference_id.clone(),
            display_name(&resolved),
            FileReferenceKind::Directory,
            root.kind,
            capabilities.clone(),
            None,
        )?;
        state.references.insert(
            reference_id,
            FileReferenceRecord {
                scope: scope.clone(),
                root_id,
                relative_path,
                kind: FileReferenceKind::Directory,
                capabilities,
                expires_at_unix_ms: None,
                prospective: false,
            },
        );
        Ok(public)
    }

    pub fn issue_existing(
        &self,
        root_id: &str,
        relative_path: &Path,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        validate_relative_path(relative_path, true)?;
        let expires_at = lifetime.expires_at(now_unix_ms)?;
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let root = state
            .roots
            .get(root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        let resolved = resolve_existing(root, relative_path)?;
        let kind = path_kind(&resolved)?;
        let capabilities = capabilities(kind, root.access, false);
        let scope = root.scope.clone();
        let root_kind = root.kind;
        let public = public_reference(
            unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate)
            })?,
            display_name(&resolved),
            kind,
            root_kind,
            capabilities.clone(),
            expires_at,
        )?;
        state.references.insert(
            public.reference_id.clone(),
            FileReferenceRecord {
                scope,
                root_id: root_id.to_owned(),
                relative_path: relative_path.to_path_buf(),
                kind,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective: false,
            },
        );
        Ok(public)
    }

    pub fn issue_readonly_descendant(
        &self,
        directory_reference_id: &str,
        scope: &FileAccessScope,
        relative_path: &Path,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        validate_relative_path(relative_path, false)?;
        let expires_at = lifetime.expires_at(now_unix_ms)?;
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let (root_id, descendant_path) = {
            let parent = state
                .references
                .get(directory_reference_id)
                .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
            if &parent.scope != scope {
                return Err(FileError::new(FileErrorKind::ScopeMismatch));
            }
            if parent
                .expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= now_unix_ms)
                || parent.kind != FileReferenceKind::Directory
                || !parent
                    .capabilities
                    .contains(&FileReferenceCapability::Enumerate)
            {
                return Err(FileError::new(FileErrorKind::AccessDenied));
            }
            (
                parent.root_id.clone(),
                parent.relative_path.join(relative_path),
            )
        };
        validate_relative_path(&descendant_path, true)?;
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let resolved = resolve_existing(root, &descendant_path)?;
        let kind = path_kind(&resolved)?;
        let capabilities = if kind == FileReferenceKind::Directory {
            vec![
                FileReferenceCapability::Read,
                FileReferenceCapability::Enumerate,
            ]
        } else {
            vec![FileReferenceCapability::Read]
        };
        let public = public_reference(
            unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate)
            })?,
            display_name(&resolved),
            kind,
            root.kind,
            capabilities.clone(),
            expires_at,
        )?;
        state.references.insert(
            public.reference_id.clone(),
            FileReferenceRecord {
                scope: scope.clone(),
                root_id,
                relative_path: descendant_path,
                kind,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective: false,
            },
        );
        Ok(public)
    }

    /// Creates a new read-only lease for an existing, currently valid file reference.
    /// The alias stays in the same identity/workspace scope and never widens capabilities.
    pub fn issue_readonly_alias(
        &self,
        source_reference_id: &str,
        scope: &FileAccessScope,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        let expires_at = lifetime.expires_at(now_unix_ms)?;
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let (root_id, relative_path) = {
            let source = state
                .references
                .get(source_reference_id)
                .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
            if &source.scope != scope {
                return Err(FileError::new(FileErrorKind::ScopeMismatch));
            }
            if source
                .expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= now_unix_ms)
            {
                return Err(FileError::new(FileErrorKind::ReferenceExpired));
            }
            if source.prospective
                || source.kind != FileReferenceKind::File
                || !source.capabilities.contains(&FileReferenceCapability::Read)
            {
                return Err(FileError::new(FileErrorKind::AccessDenied));
            }
            (source.root_id.clone(), source.relative_path.clone())
        };
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let resolved = resolve_existing(root, &relative_path)?;
        if path_kind(&resolved)? != FileReferenceKind::File {
            return Err(FileError::new(FileErrorKind::KindChanged));
        }
        let capabilities = vec![FileReferenceCapability::Read];
        let public = public_reference(
            unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate)
            })?,
            display_name(&resolved),
            FileReferenceKind::File,
            root.kind,
            capabilities.clone(),
            expires_at,
        )?;
        state.references.insert(
            public.reference_id.clone(),
            FileReferenceRecord {
                scope: scope.clone(),
                root_id,
                relative_path,
                kind: FileReferenceKind::File,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective: false,
            },
        );
        Ok(public)
    }

    pub fn issue_confirmed_write_descendant(
        &self,
        directory_reference_id: &str,
        scope: &FileAccessScope,
        relative_path: &Path,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        validate_relative_path(relative_path, false)?;
        let expires_at = lifetime.expires_at(now_unix_ms)?;
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let (root_id, descendant_path) = confirmed_descendant(
            &state,
            directory_reference_id,
            scope,
            relative_path,
            now_unix_ms,
        )?;
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        let resolved = resolve_existing(root, &descendant_path)?;
        if path_kind(&resolved)? != FileReferenceKind::File {
            return Err(FileError::new(FileErrorKind::InvalidRelativePath));
        }
        let capabilities = vec![
            FileReferenceCapability::Read,
            FileReferenceCapability::Write,
        ];
        let public = public_reference(
            unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate)
            })?,
            display_name(&resolved),
            FileReferenceKind::File,
            root.kind,
            capabilities.clone(),
            expires_at,
        )?;
        state.references.insert(
            public.reference_id.clone(),
            FileReferenceRecord {
                scope: scope.clone(),
                root_id,
                relative_path: descendant_path,
                kind: FileReferenceKind::File,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective: false,
            },
        );
        Ok(public)
    }

    pub fn issue_confirmed_new_file_descendant(
        &self,
        directory_reference_id: &str,
        scope: &FileAccessScope,
        relative_path: &Path,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        validate_relative_path(relative_path, false)?;
        let expires_at = lifetime.expires_at(now_unix_ms)?;
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let (root_id, descendant_path) = confirmed_descendant(
            &state,
            directory_reference_id,
            scope,
            relative_path,
            now_unix_ms,
        )?;
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        let resolved = resolve_new_target(root, &descendant_path)?;
        if resolved.exists() {
            return Err(FileError::new(FileErrorKind::PathAlreadyExists));
        }
        let capabilities = vec![FileReferenceCapability::Create];
        let public = public_reference(
            unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate)
            })?,
            display_name(&resolved),
            FileReferenceKind::File,
            root.kind,
            capabilities.clone(),
            expires_at,
        )?;
        state.references.insert(
            public.reference_id.clone(),
            FileReferenceRecord {
                scope: scope.clone(),
                root_id,
                relative_path: descendant_path,
                kind: FileReferenceKind::File,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective: true,
            },
        );
        Ok(public)
    }

    pub fn issue_new_file_target(
        &self,
        root_id: &str,
        relative_path: &Path,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        self.issue_new_target(
            root_id,
            relative_path,
            FileReferenceKind::File,
            lifetime,
            now_unix_ms,
        )
    }

    pub fn issue_new_target(
        &self,
        root_id: &str,
        relative_path: &Path,
        kind: FileReferenceKind,
        lifetime: FileReferenceLifetime,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        validate_relative_path(relative_path, false)?;
        let expires_at = lifetime.expires_at(now_unix_ms)?;
        let mut state = self.state()?;
        ensure_reference_capacity(&state)?;
        let root = state
            .roots
            .get(root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if root.access != AllowedRootAccess::ReadWrite {
            return Err(FileError::new(FileErrorKind::AccessDenied));
        }
        let resolved = resolve_new_target(root, relative_path)?;
        if resolved.exists() {
            return Err(FileError::new(FileErrorKind::PathAlreadyExists));
        }
        let capabilities = capabilities(kind, root.access, true);
        let scope = root.scope.clone();
        let root_kind = root.kind;
        let public = public_reference(
            unique_id("file-ref", |candidate| {
                state.references.contains_key(candidate)
            })?,
            display_name(&resolved),
            kind,
            root_kind,
            capabilities.clone(),
            expires_at,
        )?;
        state.references.insert(
            public.reference_id.clone(),
            FileReferenceRecord {
                scope,
                root_id: root_id.to_owned(),
                relative_path: relative_path.to_path_buf(),
                kind,
                capabilities,
                expires_at_unix_ms: expires_at,
                prospective: true,
            },
        );
        Ok(public)
    }

    pub fn commit_created(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        let mut state = self.state()?;
        let (root_id, relative_path, expected_kind, expires_at) = {
            let reference = state
                .references
                .get(reference_id)
                .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
            if &reference.scope != scope {
                return Err(FileError::new(FileErrorKind::ScopeMismatch));
            }
            if reference
                .expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= now_unix_ms)
            {
                return Err(FileError::new(FileErrorKind::ReferenceExpired));
            }
            if !reference.prospective {
                return Err(FileError::new(FileErrorKind::PathAlreadyExists));
            }
            (
                reference.root_id.clone(),
                reference.relative_path.clone(),
                reference.kind,
                reference.expires_at_unix_ms,
            )
        };
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let path = resolve_existing(root, &relative_path)?;
        if path_kind(&path)? != expected_kind {
            return Err(FileError::new(FileErrorKind::KindChanged));
        }
        let capabilities = capabilities(expected_kind, root.access, false);
        let root_kind = root.kind;
        let public = public_reference(
            reference_id.to_owned(),
            display_name(&path),
            expected_kind,
            root_kind,
            capabilities.clone(),
            expires_at,
        )?;
        let reference = state
            .references
            .get_mut(reference_id)
            .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
        reference.prospective = false;
        reference.capabilities = capabilities;
        Ok(public)
    }

    /// Re-projects an existing reference after its contents were replaced.
    ///
    /// Unlike `commit_created`, this preserves the identity of a
    /// non-prospective reference and never changes create lifecycle state.
    pub fn refresh_existing(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FileReference, FileError> {
        let mut state = self.state()?;
        let (root_id, relative_path, expected_kind, expires_at) = {
            let reference = state
                .references
                .get(reference_id)
                .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
            if &reference.scope != scope {
                return Err(FileError::new(FileErrorKind::ScopeMismatch));
            }
            if reference
                .expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= now_unix_ms)
            {
                return Err(FileError::new(FileErrorKind::ReferenceExpired));
            }
            if reference.prospective {
                return Err(FileError::new(FileErrorKind::PathNotFound));
            }
            (
                reference.root_id.clone(),
                reference.relative_path.clone(),
                reference.kind,
                reference.expires_at_unix_ms,
            )
        };
        let root = state
            .roots
            .get(&root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let path = resolve_existing(root, &relative_path)?;
        if path_kind(&path)? != expected_kind {
            return Err(FileError::new(FileErrorKind::KindChanged));
        }
        let capabilities = capabilities(expected_kind, root.access, false);
        let public = public_reference(
            reference_id.to_owned(),
            display_name(&path),
            expected_kind,
            root.kind,
            capabilities.clone(),
            expires_at,
        )?;
        state
            .references
            .get_mut(reference_id)
            .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?
            .capabilities = capabilities;
        Ok(public)
    }

    pub fn revoke_reference(&self, reference_id: &str) -> Result<(), FileError> {
        let mut state = self.state()?;
        let removed = state
            .references
            .remove(reference_id)
            .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
        remove_unused_user_selection_root(&mut state, &removed.root_id);
        Ok(())
    }

    /// Revokes a bounded batch without allowing a caller to partially revoke another scope.
    /// Missing references are treated as already released so cleanup remains idempotent.
    pub fn revoke_references(
        &self,
        reference_ids: &[String],
        scope: &FileAccessScope,
    ) -> Result<Vec<String>, FileError> {
        if reference_ids.is_empty() || reference_ids.len() > 1_000 {
            return Err(FileError::new(FileErrorKind::ReferenceCapacityReached));
        }
        let unique = reference_ids.iter().collect::<HashSet<_>>();
        if unique.len() != reference_ids.len() {
            return Err(FileError::new(FileErrorKind::InvalidScope));
        }
        let mut state = self.state()?;
        if reference_ids.iter().any(|reference_id| {
            state
                .references
                .get(reference_id)
                .is_some_and(|reference| &reference.scope != scope)
        }) {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let mut released = Vec::with_capacity(reference_ids.len());
        let mut roots = HashSet::new();
        for reference_id in reference_ids {
            if let Some(reference) = state.references.remove(reference_id) {
                roots.insert(reference.root_id);
                released.push(reference_id.clone());
            }
        }
        for root_id in roots {
            remove_unused_user_selection_root(&mut state, &root_id);
        }
        Ok(released)
    }

    pub fn renew_reference(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<(), FileError> {
        self.renew_references(
            &[reference_id.to_owned()],
            scope,
            now_unix_ms,
            expires_at_unix_ms,
        )
        .map(|_| ())
    }

    /// Extends an existing session lease transactionally. Every reference is validated
    /// before any expiry is changed.
    pub fn renew_references(
        &self,
        reference_ids: &[String],
        scope: &FileAccessScope,
        now_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<Vec<String>, FileError> {
        if reference_ids.is_empty() || reference_ids.len() > 1_000 {
            return Err(FileError::new(FileErrorKind::ReferenceCapacityReached));
        }
        FileReferenceLifetime::Session { expires_at_unix_ms }.expires_at(now_unix_ms)?;
        let unique = reference_ids.iter().collect::<HashSet<_>>();
        if unique.len() != reference_ids.len() {
            return Err(FileError::new(FileErrorKind::InvalidScope));
        }
        let mut state = self.state()?;
        for reference_id in reference_ids {
            let reference = state
                .references
                .get(reference_id)
                .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
            if &reference.scope != scope {
                return Err(FileError::new(FileErrorKind::ScopeMismatch));
            }
            if reference.expires_at_unix_ms.is_none() {
                return Err(FileError::new(FileErrorKind::InvalidLifetime));
            }
            if reference
                .expires_at_unix_ms
                .is_some_and(|expires_at| expires_at <= now_unix_ms)
            {
                return Err(FileError::new(FileErrorKind::ReferenceExpired));
            }
        }
        for reference_id in reference_ids {
            state
                .references
                .get_mut(reference_id)
                .expect("validated reference")
                .expires_at_unix_ms = Some(expires_at_unix_ms);
        }
        Ok(reference_ids.to_vec())
    }

    pub fn resolve(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        capability: FileReferenceCapability,
        now_unix_ms: u64,
    ) -> Result<ResolvedFilePath, FileError> {
        let state = self.state()?;
        let reference = state
            .references
            .get(reference_id)
            .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
        if &reference.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        if reference
            .expires_at_unix_ms
            .is_some_and(|expires_at| expires_at <= now_unix_ms)
        {
            return Err(FileError::new(FileErrorKind::ReferenceExpired));
        }
        if !reference.capabilities.contains(&capability) {
            return Err(FileError::new(FileErrorKind::AccessDenied));
        }
        let root = state
            .roots
            .get(&reference.root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let path = if reference.prospective {
            let path = resolve_new_target(root, &reference.relative_path)?;
            if path.exists() {
                return Err(FileError::new(FileErrorKind::PathAlreadyExists));
            }
            path
        } else {
            let path = resolve_existing(root, &reference.relative_path)?;
            if path_kind(&path)? != reference.kind {
                return Err(FileError::new(FileErrorKind::KindChanged));
            }
            path
        };
        Ok(ResolvedFilePath {
            path,
            kind: reference.kind,
        })
    }

    pub fn resolve_recovery_file(
        &self,
        reference_id: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResolvedFilePath, FileError> {
        let state = self.state()?;
        let reference = state
            .references
            .get(reference_id)
            .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
        if &reference.scope != scope {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        if reference
            .expires_at_unix_ms
            .is_some_and(|expires_at| expires_at <= now_unix_ms)
        {
            return Err(FileError::new(FileErrorKind::ReferenceExpired));
        }
        if reference.prospective
            || reference.kind != FileReferenceKind::File
            || !reference
                .capabilities
                .contains(&FileReferenceCapability::Write)
        {
            return Err(FileError::new(FileErrorKind::AccessDenied));
        }
        let root = state
            .roots
            .get(&reference.root_id)
            .ok_or_else(|| FileError::new(FileErrorKind::RootNotFound))?;
        if &root.scope != scope || root.access != AllowedRootAccess::ReadWrite {
            return Err(FileError::new(FileErrorKind::ScopeMismatch));
        }
        let candidate = root.path.join(&reference.relative_path);
        let parent = candidate
            .parent()
            .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?
            .canonicalize()
            .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
        if !parent.starts_with(&root.path) {
            return Err(FileError::new(FileErrorKind::PathEscapesRoot));
        }
        let name = candidate
            .file_name()
            .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?;
        let path = parent.join(name);
        if path.exists() {
            let canonical = path
                .canonicalize()
                .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
            if !canonical.starts_with(&root.path) || !canonical.is_file() {
                return Err(FileError::new(FileErrorKind::PathEscapesRoot));
            }
            return Ok(ResolvedFilePath {
                path: canonical,
                kind: FileReferenceKind::File,
            });
        }
        Ok(ResolvedFilePath {
            path,
            kind: FileReferenceKind::File,
        })
    }

    pub fn revoke_scope(&self, scope: &FileAccessScope) -> Result<(), FileError> {
        let mut state = self.state()?;
        let removed_roots = state
            .roots
            .iter()
            .filter(|(_, root)| &root.scope == scope)
            .map(|(root_id, _)| root_id.clone())
            .collect::<Vec<_>>();
        state.roots.retain(|_, root| &root.scope != scope);
        state.references.retain(|_, reference| {
            &reference.scope != scope && !removed_roots.contains(&reference.root_id)
        });
        Ok(())
    }

    pub fn purge_expired(&self, now_unix_ms: u64) -> Result<(), FileError> {
        let mut state = self.state()?;
        state.references.retain(|_, reference| {
            reference
                .expires_at_unix_ms
                .is_none_or(|expires_at| expires_at > now_unix_ms)
        });
        let active_roots = state
            .references
            .values()
            .map(|reference| reference.root_id.clone())
            .collect::<HashSet<_>>();
        state.roots.retain(|root_id, root| {
            root.kind != FileReferenceRootKind::UserSelection || active_roots.contains(root_id)
        });
        Ok(())
    }

    pub fn clear(&self) -> Result<(), FileError> {
        let mut state = self.state()?;
        state.references.clear();
        state.roots.clear();
        Ok(())
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, RegistryState>, FileError> {
        self.state
            .lock()
            .map_err(|_| FileError::new(FileErrorKind::StateUnavailable))
    }
}

fn confirmed_descendant(
    state: &RegistryState,
    directory_reference_id: &str,
    scope: &FileAccessScope,
    relative_path: &Path,
    now_unix_ms: u64,
) -> Result<(String, PathBuf), FileError> {
    let parent = state
        .references
        .get(directory_reference_id)
        .ok_or_else(|| FileError::new(FileErrorKind::ReferenceNotFound))?;
    if &parent.scope != scope {
        return Err(FileError::new(FileErrorKind::ScopeMismatch));
    }
    if parent
        .expires_at_unix_ms
        .is_some_and(|expires_at| expires_at <= now_unix_ms)
        || parent.kind != FileReferenceKind::Directory
        || !parent
            .capabilities
            .contains(&FileReferenceCapability::Enumerate)
    {
        return Err(FileError::new(FileErrorKind::AccessDenied));
    }
    let descendant = parent.relative_path.join(relative_path);
    validate_relative_path(&descendant, true)?;
    Ok((parent.root_id.clone(), descendant))
}

fn remove_unused_user_selection_root(state: &mut RegistryState, root_id: &str) {
    let root_still_used = state
        .references
        .values()
        .any(|reference| reference.root_id == root_id);
    if !root_still_used
        && state
            .roots
            .get(root_id)
            .is_some_and(|root| root.kind == FileReferenceRootKind::UserSelection)
    {
        state.roots.remove(root_id);
    }
}

fn ensure_reference_capacity(state: &RegistryState) -> Result<(), FileError> {
    if state.references.len() >= MAX_REFERENCES {
        Err(FileError::new(FileErrorKind::ReferenceCapacityReached))
    } else {
        Ok(())
    }
}

fn resolve_existing(root: &AllowedRootRecord, relative: &Path) -> Result<PathBuf, FileError> {
    let candidate = root.path.join(relative);
    let canonical = candidate
        .canonicalize()
        .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
    if !canonical.starts_with(&root.path) {
        return Err(FileError::new(FileErrorKind::PathEscapesRoot));
    }
    Ok(canonical)
}

fn resolve_new_target(root: &AllowedRootRecord, relative: &Path) -> Result<PathBuf, FileError> {
    let candidate = root.path.join(relative);
    let parent = candidate
        .parent()
        .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?
        .canonicalize()
        .map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
    if !parent.is_dir() || !parent.starts_with(&root.path) {
        return Err(FileError::new(FileErrorKind::PathEscapesRoot));
    }
    let name = candidate
        .file_name()
        .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?;
    Ok(parent.join(name))
}

fn path_kind(path: &Path) -> Result<FileReferenceKind, FileError> {
    let metadata = fs::metadata(path).map_err(|_| FileError::new(FileErrorKind::PathNotFound))?;
    if metadata.is_file() {
        Ok(FileReferenceKind::File)
    } else if metadata.is_dir() {
        Ok(FileReferenceKind::Directory)
    } else {
        Err(FileError::new(FileErrorKind::InvalidRoot))
    }
}

fn capabilities(
    kind: FileReferenceKind,
    access: AllowedRootAccess,
    prospective: bool,
) -> Vec<FileReferenceCapability> {
    let mut result = if prospective {
        vec![
            FileReferenceCapability::Create,
            FileReferenceCapability::Write,
        ]
    } else {
        vec![FileReferenceCapability::Read]
    };
    if !prospective && kind == FileReferenceKind::Directory {
        result.push(FileReferenceCapability::Enumerate);
    }
    if !prospective && access == AllowedRootAccess::ReadWrite {
        result.push(FileReferenceCapability::Write);
    }
    result.sort_unstable();
    result
}

fn public_reference(
    reference_id: String,
    mut display_name: String,
    kind: FileReferenceKind,
    root_kind: FileReferenceRootKind,
    capabilities: Vec<FileReferenceCapability>,
    expires_at_unix_ms: Option<u64>,
) -> Result<FileReference, FileError> {
    if kind == FileReferenceKind::Directory && display_name.len() > 255 {
        // Bound only the directory label. The stored path and file names used
        // by file readers and save targets are unchanged.
        let mut end = 255;
        while !display_name.is_char_boundary(end) {
            end -= 1;
        }
        display_name.truncate(end);
        if display_name.trim().is_empty() {
            display_name = "Selected folder".to_owned();
        }
    }
    let reference = FileReference {
        reference_id,
        display_name,
        kind,
        root_kind,
        capabilities,
        expires_at_unix_ms,
    };
    reference
        .validate()
        .map_err(|_| FileError::new(FileErrorKind::InvalidRoot))?;
    Ok(reference)
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("Selected folder")
        .to_owned()
}

fn validate_relative_path(path: &Path, allow_empty: bool) -> Result<(), FileError> {
    if path.is_absolute() || contains_parent_component(path) {
        return Err(FileError::new(FileErrorKind::InvalidRelativePath));
    }
    let components = path.components().collect::<Vec<_>>();
    if (!allow_empty && components.is_empty())
        || components
            .iter()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(FileError::new(FileErrorKind::InvalidRelativePath));
    }
    for component in components {
        let Component::Normal(value) = component else {
            return Err(FileError::new(FileErrorKind::InvalidRelativePath));
        };
        validate_windows_component(
            value
                .to_str()
                .ok_or_else(|| FileError::new(FileErrorKind::InvalidRelativePath))?,
        )?;
    }
    Ok(())
}

fn validate_windows_component(value: &str) -> Result<(), FileError> {
    if value.is_empty()
        || value.encode_utf16().count() > 255
        || value.ends_with([' ', '.'])
        || value
            .chars()
            .any(|character| character < ' ' || r#"<>:"/\|?*"#.contains(character))
    {
        return Err(FileError::new(FileErrorKind::InvalidRelativePath));
    }
    let base = value
        .split('.')
        .next()
        .unwrap_or(value)
        .to_ascii_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || base.strip_prefix("COM").is_some_and(|suffix| {
            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
        || base.strip_prefix("LPT").is_some_and(|suffix| {
            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
    {
        return Err(FileError::new(FileErrorKind::ReservedWindowsName));
    }
    Ok(())
}

fn contains_parent_component(path: &Path) -> bool {
    path.components()
        .any(|component| component == Component::ParentDir)
}

fn validate_identifier(value: &str) -> Result<(), FileError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        Err(FileError::new(FileErrorKind::InvalidScope))
    } else {
        Ok(())
    }
}

fn unique_id(prefix: &str, exists: impl Fn(&str) -> bool) -> Result<String, FileError> {
    for _ in 0..8 {
        let mut bytes = [0_u8; 16];
        fill(&mut bytes).map_err(|_| FileError::new(FileErrorKind::RandomUnavailable))?;
        if bytes.iter().all(|byte| *byte == 0) {
            continue;
        }
        let suffix = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let candidate = format!("{prefix}-{suffix}");
        if !exists(&candidate) {
            return Ok(candidate);
        }
    }
    Err(FileError::new(FileErrorKind::RandomUnavailable))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn fixture() -> (PathBuf, FileAccessScope, ControlledFileRegistry, String) {
        let root = std::env::temp_dir().join(format!(
            "yichen-files-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("root");
        fs::write(root.join("notes.txt"), b"notes").expect("file");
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
    fn existing_reference_is_opaque_scoped_and_revalidated() {
        let (root, scope, registry, root_id) = fixture();
        let reference = registry
            .issue_existing(
                &root_id,
                Path::new("notes.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 2_000,
                },
                1_000,
            )
            .expect("reference");
        assert!(!reference.reference_id.contains("notes"));
        assert_eq!(reference.display_name, "notes.txt");
        let resolved = registry
            .resolve(
                &reference.reference_id,
                &scope,
                FileReferenceCapability::Read,
                1_500,
            )
            .expect("resolve");
        assert_eq!(resolved.as_path(), root.join("notes.txt"));
        let other = FileAccessScope::new("person-02".to_owned(), None).expect("other");
        assert_eq!(
            registry
                .resolve(
                    &reference.reference_id,
                    &other,
                    FileReferenceCapability::Read,
                    1_500,
                )
                .expect_err("scope")
                .kind(),
            FileErrorKind::ScopeMismatch
        );
        assert_eq!(
            registry
                .resolve(
                    &reference.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    2_000,
                )
                .expect_err("expired")
                .kind(),
            FileErrorKind::ReferenceExpired
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn descendant_reference_is_read_only_and_confined_to_the_parent_directory() {
        let (root, scope, registry, root_id) = fixture();
        let directory = registry
            .issue_existing(
                &root_id,
                Path::new(""),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("directory");
        let child = registry
            .issue_readonly_descendant(
                &directory.reference_id,
                &scope,
                Path::new("notes.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 100,
                },
                1,
            )
            .expect("child");
        assert_eq!(child.capabilities, vec![FileReferenceCapability::Read]);
        assert!(
            registry
                .resolve(
                    &child.reference_id,
                    &scope,
                    FileReferenceCapability::Write,
                    2,
                )
                .is_err()
        );
        assert!(
            registry
                .issue_readonly_descendant(
                    &directory.reference_id,
                    &scope,
                    Path::new("../outside.txt"),
                    FileReferenceLifetime::Persistent,
                    1,
                )
                .is_err()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn retained_user_directory_survives_picker_expiry_without_widening_scope() {
        let (root, scope, registry, _root_id) = fixture();
        let selected = registry
            .register_user_selection(scope.clone(), &root, 1_000, 2_000)
            .expect("selection");
        let retained = registry
            .retain_readonly_directory_reference(&selected.reference_id, &scope, 1_500)
            .expect("retained directory");

        assert_eq!(retained.expires_at_unix_ms, None);
        assert_eq!(retained.capabilities, selected.capabilities);
        assert!(
            registry
                .resolve(
                    &retained.reference_id,
                    &scope,
                    FileReferenceCapability::Enumerate,
                    20_000,
                )
                .is_ok()
        );
        let other = FileAccessScope::new("person-02".to_owned(), None).expect("other");
        assert_eq!(
            registry
                .resolve(
                    &retained.reference_id,
                    &other,
                    FileReferenceCapability::Enumerate,
                    20_000,
                )
                .expect_err("scope isolation")
                .kind(),
            FileErrorKind::ScopeMismatch
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn batch_revoke_is_scoped_atomic_and_idempotent() {
        let (root, scope, registry, root_id) = fixture();
        let first = registry
            .issue_existing(
                &root_id,
                Path::new("notes.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 5_000,
                },
                1_000,
            )
            .expect("first reference");
        let second = registry
            .issue_existing(
                &root_id,
                Path::new("notes.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 5_000,
                },
                1_000,
            )
            .expect("second reference");
        let other_scope = FileAccessScope::new("person-02".to_owned(), None).expect("other scope");
        let foreign = registry
            .register_user_selection(other_scope, &root.join("notes.txt"), 1_000, 5_000)
            .expect("foreign reference");

        let mixed = vec![first.reference_id.clone(), foreign.reference_id];
        assert_eq!(
            registry
                .revoke_references(&mixed, &scope)
                .expect_err("mixed-scope release must be atomic")
                .kind(),
            FileErrorKind::ScopeMismatch
        );
        assert!(
            registry
                .resolve(
                    &first.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    1_001,
                )
                .is_ok()
        );

        let requested = vec![
            first.reference_id.clone(),
            "file-ref-already-gone".to_owned(),
        ];
        assert_eq!(
            registry
                .revoke_references(&requested, &scope)
                .expect("idempotent batch release"),
            vec![first.reference_id.clone()]
        );
        assert!(
            registry
                .revoke_references(&requested, &scope)
                .expect("repeat release")
                .is_empty()
        );
        assert!(
            registry
                .resolve(
                    &second.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    1_001,
                )
                .is_ok()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn batch_renew_validates_every_reference_before_mutation() {
        let (root, scope, registry, root_id) = fixture();
        let renewable = registry
            .issue_existing(
                &root_id,
                Path::new("notes.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 2_000,
                },
                1_000,
            )
            .expect("renewable reference");
        let expired = registry
            .issue_existing(
                &root_id,
                Path::new("notes.txt"),
                FileReferenceLifetime::Session {
                    expires_at_unix_ms: 1_500,
                },
                1_000,
            )
            .expect("short reference");
        let batch = vec![renewable.reference_id.clone(), expired.reference_id];

        assert_eq!(
            registry
                .renew_references(&batch, &scope, 1_500, 4_000)
                .expect_err("expired member rejects the complete batch")
                .kind(),
            FileErrorKind::ReferenceExpired
        );
        assert_eq!(
            registry
                .resolve(
                    &renewable.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    2_000,
                )
                .expect_err("the first reference must not have been renewed")
                .kind(),
            FileErrorKind::ReferenceExpired
        );

        let renewed = registry
            .renew_references(
                std::slice::from_ref(&renewable.reference_id),
                &scope,
                1_900,
                4_000,
            )
            .expect("renew reference");
        assert_eq!(renewed, vec![renewable.reference_id.clone()]);
        assert!(
            registry
                .resolve(
                    &renewable.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    3_999,
                )
                .is_ok()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn traversal_absolute_and_windows_reserved_names_are_rejected() {
        let (root, _scope, registry, root_id) = fixture();
        for path in [Path::new("../outside.txt"), Path::new("CON.txt")] {
            assert!(
                registry
                    .issue_existing(&root_id, path, FileReferenceLifetime::Persistent, 1)
                    .is_err()
            );
        }
        assert!(
            registry
                .issue_existing(
                    &root_id,
                    &root.join("notes.txt"),
                    FileReferenceLifetime::Persistent,
                    1,
                )
                .is_err()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn new_target_requires_writable_root_existing_parent_and_no_overwrite() {
        let (root, scope, registry, root_id) = fixture();
        let target = registry
            .issue_new_file_target(
                &root_id,
                Path::new("new.txt"),
                FileReferenceLifetime::Persistent,
                1,
            )
            .expect("target");
        assert_eq!(
            registry
                .resolve(
                    &target.reference_id,
                    &scope,
                    FileReferenceCapability::Create,
                    2,
                )
                .expect("resolve")
                .as_path(),
            root.join("new.txt")
        );
        fs::write(root.join("new.txt"), b"occupied").expect("occupy");
        assert_eq!(
            registry
                .resolve(
                    &target.reference_id,
                    &scope,
                    FileReferenceCapability::Create,
                    2,
                )
                .expect_err("overwrite")
                .kind(),
            FileErrorKind::PathAlreadyExists
        );
        assert!(
            registry
                .issue_new_file_target(
                    &root_id,
                    Path::new("missing/child.txt"),
                    FileReferenceLifetime::Persistent,
                    1,
                )
                .is_err()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn user_selection_is_exact_read_only_and_revocable() {
        let (root, scope, registry, _root_id) = fixture();
        let reference = registry
            .register_user_selection(scope.clone(), &root.join("notes.txt"), 10, 20)
            .expect("selection");
        assert_eq!(reference.capabilities, vec![FileReferenceCapability::Read]);
        assert_eq!(reference.root_kind, FileReferenceRootKind::UserSelection);
        registry.revoke_scope(&scope).expect("revoke");
        assert_eq!(
            registry
                .resolve(
                    &reference.reference_id,
                    &scope,
                    FileReferenceCapability::Read,
                    11,
                )
                .expect_err("revoked")
                .kind(),
            FileErrorKind::ReferenceNotFound
        );
        fs::remove_dir_all(root).expect("cleanup");
    }
}
