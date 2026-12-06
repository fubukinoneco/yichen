use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use yichen_contracts::{
    FilePreview, FilePreviewRequest, FileReferenceKind, ResourceAssociatedFile, ResourceLocalFacts,
    ResourceOpenLocalLocationResult, ResourcePreviewRequest,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope, FileReferenceLifetime, FileService};

const ACCESS_REFERENCE_LIFETIME_MS: u64 = 600_000;

#[derive(Default)]
pub struct ResourceLocationCache {
    entries: Mutex<BTreeMap<String, CachedResourceLocation>>,
}

#[derive(Clone)]
pub(crate) struct CachedResourceLocation {
    #[cfg(test)]
    pub library_id: String,
    pub resource_id: u64,
    pub root_reference_id: String,
    pub credential_relative_path: PathBuf,
    pub primary_relative_path: PathBuf,
    pub associated_files: BTreeMap<String, CachedAssociatedFile>,
    pub local_facts: ResourceLocalFacts,
}

#[derive(Clone)]
pub(crate) struct CachedAssociatedFile {
    pub descriptor: ResourceAssociatedFile,
    pub relative_path: PathBuf,
}

impl ResourceLocationCache {
    #[cfg(test)]
    pub(crate) fn replace_library(
        &self,
        library_id: &str,
        locations: BTreeMap<String, CachedResourceLocation>,
    ) -> Result<(), ResourceAccessError> {
        if library_id.is_empty()
            || locations.values().any(|location| {
                location.library_id != library_id
                    || location.resource_id == 0
                    || location.primary_relative_path.as_os_str().is_empty()
                    || location.primary_relative_path.is_absolute()
                    || location.credential_relative_path.as_os_str().is_empty()
                    || location.credential_relative_path.is_absolute()
            })
        {
            return Err(access_error(ResourceAccessErrorKind::InvalidRequest));
        }
        let mut entries = self
            .entries
            .lock()
            .map_err(|_| access_error(ResourceAccessErrorKind::StateUnavailable))?;
        entries.retain(|_, location| location.library_id != library_id);
        entries.extend(locations);
        Ok(())
    }

    pub fn clear(&self) -> Result<(), ResourceAccessError> {
        self.entries
            .lock()
            .map_err(|_| access_error(ResourceAccessErrorKind::StateUnavailable))?
            .clear();
        Ok(())
    }

    fn location(
        &self,
        location_key: &str,
        resource_id: u64,
    ) -> Result<CachedResourceLocation, ResourceAccessError> {
        self.entries
            .lock()
            .map_err(|_| access_error(ResourceAccessErrorKind::StateUnavailable))?
            .get(location_key)
            .filter(|location| location.resource_id == resource_id)
            .cloned()
            .ok_or_else(|| access_error(ResourceAccessErrorKind::LocalLocationUnavailable))
    }

    pub(crate) fn location_by_resource_id(
        &self,
        resource_id: u64,
    ) -> Result<CachedResourceLocation, ResourceAccessError> {
        if resource_id == 0 {
            return Err(access_error(ResourceAccessErrorKind::InvalidRequest));
        }
        let entries = self
            .entries
            .lock()
            .map_err(|_| access_error(ResourceAccessErrorKind::StateUnavailable))?;
        let mut matches = entries
            .values()
            .filter(|location| location.resource_id == resource_id);
        let location = matches
            .next()
            .cloned()
            .ok_or_else(|| access_error(ResourceAccessErrorKind::LocalLocationUnavailable))?;
        if matches.next().is_some() {
            return Err(access_error(ResourceAccessErrorKind::StateUnavailable));
        }
        Ok(location)
    }
}

pub trait LocalResourceLocationOpener {
    fn open_location(
        &self,
        path: &Path,
        kind: FileReferenceKind,
    ) -> Result<(), ResourceAccessError>;
}

pub struct ResourceAccessService<'a> {
    registry: &'a ControlledFileRegistry,
    locations: &'a ResourceLocationCache,
}

impl<'a> ResourceAccessService<'a> {
    #[must_use]
    pub const fn new(
        registry: &'a ControlledFileRegistry,
        locations: &'a ResourceLocationCache,
    ) -> Self {
        Self {
            registry,
            locations,
        }
    }

    pub fn preview(
        &self,
        request: &ResourcePreviewRequest,
        location_key: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<FilePreview, ResourceAccessError> {
        request
            .validate()
            .map_err(|_| access_error(ResourceAccessErrorKind::InvalidRequest))?;
        let reference =
            self.issue_primary(location_key, request.resource_id, scope, now_unix_ms)?;
        FileService::new(self.registry)
            .preview(
                &FilePreviewRequest {
                    reference_id: reference.reference_id,
                    max_bytes: request.max_bytes,
                },
                scope,
                now_unix_ms,
            )
            .map_err(|_| access_error(ResourceAccessErrorKind::PreviewUnavailable))
    }

    pub fn open_local_location(
        &self,
        resource_id: u64,
        location_key: &str,
        scope: &FileAccessScope,
        now_unix_ms: u64,
        opener: &dyn LocalResourceLocationOpener,
    ) -> Result<ResourceOpenLocalLocationResult, ResourceAccessError> {
        if resource_id == 0 {
            return Err(access_error(ResourceAccessErrorKind::InvalidRequest));
        }
        let reference = self.issue_primary(location_key, resource_id, scope, now_unix_ms)?;
        let resolved = self
            .registry
            .resolve(
                &reference.reference_id,
                scope,
                yichen_contracts::FileReferenceCapability::Read,
                now_unix_ms,
            )
            .map_err(|_| access_error(ResourceAccessErrorKind::ReferenceRejected))?;
        opener.open_location(resolved.as_path(), resolved.kind())?;
        Ok(ResourceOpenLocalLocationResult {
            resource_id,
            opened: true,
        })
    }

    fn issue_primary(
        &self,
        location_key: &str,
        resource_id: u64,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<yichen_contracts::FileReference, ResourceAccessError> {
        let location = self.locations.location(location_key, resource_id)?;
        self.issue_descendant(
            &location,
            &location.primary_relative_path,
            scope,
            now_unix_ms,
        )
    }

    pub(crate) fn issue_descendant(
        &self,
        location: &CachedResourceLocation,
        relative_path: &Path,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<yichen_contracts::FileReference, ResourceAccessError> {
        let expires_at_unix_ms = now_unix_ms
            .checked_add(ACCESS_REFERENCE_LIFETIME_MS)
            .ok_or_else(|| access_error(ResourceAccessErrorKind::InvalidRequest))?;
        self.registry
            .issue_readonly_descendant(
                &location.root_reference_id,
                scope,
                relative_path,
                FileReferenceLifetime::Session { expires_at_unix_ms },
                now_unix_ms,
            )
            .map_err(|_| access_error(ResourceAccessErrorKind::ReferenceRejected))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceAccessErrorKind {
    InvalidRequest,
    LocalLocationUnavailable,
    ReferenceRejected,
    PreviewUnavailable,
    LaunchFailed,
    StateUnavailable,
}

pub struct ResourceAccessError {
    kind: ResourceAccessErrorKind,
}

impl ResourceAccessError {
    #[must_use]
    pub const fn new(kind: ResourceAccessErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ResourceAccessErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceAccessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceAccessError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceAccessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen resource access error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceAccessError {}

const fn access_error(kind: ResourceAccessErrorKind) -> ResourceAccessError {
    ResourceAccessError { kind }
}
