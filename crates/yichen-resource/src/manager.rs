use std::collections::BTreeMap;
#[cfg(feature = "temporary-auth-bypass")]
use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    FileReferenceCapability, FileReferenceKind, RESOURCE_CREDENTIAL_SCHEMA_ID,
    RESOURCE_CREDENTIAL_SCHEMA_VERSION, RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
    RESOURCE_MANAGER_MAX_ITEM_SUMMARY, RESOURCE_MANIFEST_FILE, ResourceBoundaryEntry,
    ResourceBoundaryEntryKind, ResourceBoundaryKind, ResourceBoundaryManifest, ResourceCredential,
    ResourceExtensionDeclaration, ResourceIndexDocument, ResourceManagerFactCompleteness,
    ResourceManagerIconFallbackKind, ResourceManagerIndexStatus, ResourceManagerItemIconDescriptor,
    ResourceManagerItemSummary, ResourceManagerItemUserMetadata,
    ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
    ResourceManagerCredentialRejection, ResourceManagerImportDiagnostics,
    ResourceManagerResourceInfo, ResourceManagerScanReport, ResourceManagerScanRequest,
    ResourceManagerSourceIssue,
};
use yichen_files::{ControlledFileRegistry, FileAccessScope};

use crate::credential_authority::{
    project_resource_information_completion_item_ids, project_resource_stage2_admissions,
    project_resource_stage2_information_previews,
};
use crate::database_index_authority::project_resource_database_gate_items;
use crate::temporary_index_commit::{
    TEMPORARY_INDEX_EXTENSION_NAMESPACE, TEMPORARY_INDEX_EXTENSION_REF,
};
use crate::{
    CredentialFileLock, ResourceCredentialErrorKind, ResourceCredentialPackage,
    ResourceIndexDocumentCodecErrorKind, credential_destination_is_reserved,
    decode_resource_index_document, existing_backup_path, metadata_is_link_like, package_files,
    read_package, reassign_imported_package, rebind_package_index_document, recover_backup,
    replace_package, write_new_package,
};

/// Legacy fixed file name retained for compatibility. Discovery accepts every
/// `.ycr` file name; new credentials do not use this fixed name.
pub const RESOURCE_CREDENTIAL_ARCHIVE_FILE: &str = "yichen-resource.ycr";
/// Stable, copy-only credential template kept in each person's managed outbox.
pub const RESOURCE_CREDENTIAL_TEMPLATE_FILE: &str = "resource-credential-template.ycr";
const RESOURCE_CREDENTIAL_FALLBACK_STEM: &str = "resource";
const RESOURCE_CREDENTIAL_EXTENSION: &str = ".ycr";
const MAX_CREDENTIAL_NAME_ATTEMPTS: u32 = 1_024;
// PostgreSQL-backed identities are positive signed BIGINT values, so this
// marker can never collide with a durable allocation.
const RESOURCE_CREDENTIAL_TEMPLATE_ID: u64 = u64::MAX;
const RESOURCE_CREDENTIAL_TEMPLATE_TIME_UNIX_MS: u64 = 1;
const RESOURCE_CREDENTIAL_TEMPLATE_DISPLAY_NAME: &str = "YiChen blank resource credential";
const WINDOWS_MAX_FILE_NAME_UTF16_UNITS: usize = 255;
const MANAGER_METADATA_EXTRACTOR_ID: &str = "yichen.resource.metadata";
const MANAGER_METADATA_EXTRACTOR_VERSION: &str = "1";
const RESOURCE_INDEX_DOCUMENT_INVALID_FEEDBACK: &str = "resource.index_document_invalid";
const RESOURCE_INDEX_DOCUMENT_SCHEMA_UNSUPPORTED_FEEDBACK: &str =
    "resource.index_document_schema_unsupported";
pub const RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE: &str =
    "yichen.resource.user_metadata_v1";
const RESOURCE_MANAGER_USER_METADATA_EXTENSION_REF: &str =
    "extensions/yichen-resource-user-metadata-v1.json";
const RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID: &str = "yichen.resource_user_metadata";
const RESOURCE_MANAGER_USER_METADATA_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceManagerUserMetadataExtension {
    schema_id: String,
    schema_version: u32,
    resource_id: u64,
    metadata_revision: u64,
    items: BTreeMap<String, ResourceManagerItemUserMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceManagerUserMetadataProjection {
    pub presentation_revision: u64,
    pub items: BTreeMap<String, ResourceManagerItemUserMetadata>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyResourceManagerUserMetadataExtension {
    schema_id: String,
    schema_version: u32,
    resource_id: u64,
    metadata_revision: u64,
    items: BTreeMap<String, LegacyResourceManagerItemUserMetadata>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LegacyResourceManagerItemUserMetadata {
    display_name: Option<String>,
    tags: Vec<String>,
    icon_ref: Option<String>,
    icon_source_path: Option<String>,
}

pub struct ResourceManagerCredentialAcquirer;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleFileCredentialPackageRequest {
    pub resource_id: u64,
    pub display_name: String,
    pub primary_entry: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub modified_at_unix_ms: Option<u64>,
    pub now_unix_ms: u64,
}

#[cfg(feature = "temporary-auth-bypass")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedDirectoryCredentialEntry {
    pub relative_ref: String,
    pub media_type: Option<String>,
    pub size_bytes: u64,
    pub sha256: String,
    pub modified_at_unix_ms: Option<u64>,
}

#[cfg(feature = "temporary-auth-bypass")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryCredentialPackageRequest {
    pub resource_id: u64,
    pub display_name: String,
    pub entries: Vec<ManagedDirectoryCredentialEntry>,
    pub now_unix_ms: u64,
}

impl ResourceManagerCredentialAcquirer {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Ensures the application's one copy-only blank template is available.
    /// Identity allocation is deliberately deferred until a copied template is
    /// discovered in a resource folder.
    pub fn acquire_managed(&self, output_directory: &Path) -> Result<String, ResourceManagerError> {
        validate_managed_template_directory(output_directory)?;
        let target = output_directory.join(RESOURCE_CREDENTIAL_TEMPLATE_FILE);
        let _lock = CredentialFileLock::acquire(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        recover_backup(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        if read_package(&target)
            .ok()
            .as_ref()
            .is_some_and(is_exact_manager_credential_template)
        {
            return Ok(RESOURCE_CREDENTIAL_TEMPLATE_FILE.to_owned());
        }
        regenerate_managed_template_locked(&target)?;
        Ok(RESOURCE_CREDENTIAL_TEMPLATE_FILE.to_owned())
    }

    /// Internal repair primitive. It is intentionally not connected to a
    /// desktop command; the public workflow only gets and copies the template.
    #[doc(hidden)]
    pub fn regenerate_managed_template(
        &self,
        output_directory: &Path,
    ) -> Result<String, ResourceManagerError> {
        validate_managed_template_directory(output_directory)?;
        let target = output_directory.join(RESOURCE_CREDENTIAL_TEMPLATE_FILE);
        let _lock = CredentialFileLock::acquire(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        recover_backup(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        regenerate_managed_template_locked(&target)?;
        Ok(RESOURCE_CREDENTIAL_TEMPLATE_FILE.to_owned())
    }

    /// Persists a validated single-file credential inside a manager-owned
    /// resource directory. Existing credentials are accepted only when their
    /// complete package is identical, which makes crash recovery idempotent.
    pub fn persist_single_file_managed(
        &self,
        output_directory: &Path,
        package: &ResourceCredentialPackage,
    ) -> Result<String, ResourceManagerError> {
        validate_managed_template_directory(output_directory)?;
        package_files(package)
            .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
        let expected_display_name = package_name_for_directory(output_directory);
        if package.credential.boundary_kind != ResourceBoundaryKind::SingleFile
            || package.credential.display_name != expected_display_name
            || package.manifest.entries.len() != 1
            || package.manifest.entries[0].kind != ResourceBoundaryEntryKind::File
            || package.manifest.entries[0].relative_ref != package.credential.primary_entry
            || package.manifest.entries[0].size_bytes.is_none()
            || !package.manifest.associated_files.is_empty()
        {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        let root = output_directory
            .canonicalize()
            .map_err(|_| manager_error(ResourceManagerErrorKind::RootDirectoryUnavailable))?;
        let lexical_source = root.join(&package.credential.primary_entry);
        let metadata = fs::symlink_metadata(&lexical_source)
            .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        if !metadata.is_file() || metadata_is_link_like(&metadata) {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        let source = lexical_source
            .canonicalize()
            .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        if !source.starts_with(&root)
            || package.manifest.entries[0].size_bytes != Some(metadata.len())
        {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }

        let target = managed_credential_destination(
            &root,
            &expected_display_name,
            package.credential.resource_id,
        )?;
        let file_name = file_name(&target)?;
        let _lock = CredentialFileLock::acquire(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        recover_backup(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {
                let current = read_package(&target)
                    .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
                if current.credential != package.credential
                    || current.manifest != package.manifest
                    || current.extension_metadata != package.extension_metadata
                {
                    return Err(manager_error(
                        ResourceManagerErrorKind::CredentialAlreadyExists,
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_new_package(&target, package)
                    .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
            }
            _ => {
                return Err(manager_error(
                    ResourceManagerErrorKind::CredentialWriteFailed,
                ));
            }
        }
        Ok(file_name)
    }

    /// Persists a directory credential only after the complete declared file
    /// inventory has been rechecked inside the exact managed directory.
    #[cfg(feature = "temporary-auth-bypass")]
    pub fn persist_directory_managed(
        &self,
        output_directory: &Path,
        package: &ResourceCredentialPackage,
    ) -> Result<String, ResourceManagerError> {
        validate_managed_template_directory(output_directory)?;
        package_files(package)
            .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
        let expected_display_name = package_name_for_directory(output_directory);
        if package.credential.boundary_kind != ResourceBoundaryKind::Directory
            || package.credential.display_name != expected_display_name
            || package.credential.primary_entry != "."
            || package.manifest.entries.len() < 2
            || !package.manifest.entries.first().is_some_and(|entry| {
                entry.relative_ref == "." && entry.kind == ResourceBoundaryEntryKind::Directory
            })
            || !package.manifest.associated_files.is_empty()
        {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        let root = output_directory
            .canonicalize()
            .map_err(|_| manager_error(ResourceManagerErrorKind::RootDirectoryUnavailable))?;
        let target = managed_credential_destination(
            &root,
            &expected_display_name,
            package.credential.resource_id,
        )?;
        let file_name = file_name(&target)?;
        let expected_files = package
            .manifest
            .entries
            .iter()
            .skip(1)
            .map(|entry| entry.relative_ref.clone())
            .collect::<BTreeSet<_>>();
        if managed_directory_file_inventory(&root, &root, &file_name)? != expected_files {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        for entry in package.manifest.entries.iter().skip(1) {
            if entry.kind != ResourceBoundaryEntryKind::File {
                return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
            }
            let lexical = root.join(Path::new(&entry.relative_ref));
            let metadata = fs::symlink_metadata(&lexical)
                .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
            if !metadata.is_file()
                || metadata_is_link_like(&metadata)
                || entry.size_bytes != Some(metadata.len())
            {
                return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
            }
            let source = lexical
                .canonicalize()
                .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
            if !source.starts_with(&root) {
                return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
            }
        }
        let _lock = CredentialFileLock::acquire(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        recover_backup(&target)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {
                let current = read_package(&target)
                    .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
                if current.credential != package.credential
                    || current.manifest != package.manifest
                    || current.extension_metadata != package.extension_metadata
                {
                    return Err(manager_error(
                        ResourceManagerErrorKind::CredentialAlreadyExists,
                    ));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_new_package(&target, package)
                    .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
            }
            _ => {
                return Err(manager_error(
                    ResourceManagerErrorKind::CredentialWriteFailed,
                ));
            }
        }
        Ok(file_name)
    }
}

fn managed_credential_destination(
    folder: &Path,
    display_name: &str,
    resource_id: u64,
) -> Result<PathBuf, ResourceManagerError> {
    let preferred = folder.join(numbered_credential_file_name(resource_id, 1));
    let legacy = folder.join(legacy_credential_file_name_for_package(display_name));
    if legacy == preferred || !credential_name_reserved(&legacy)? {
        return Ok(preferred);
    }
    if credential_name_reserved(&preferred)? {
        return Err(manager_error(ResourceManagerErrorKind::CredentialAlreadyExists));
    }
    Ok(legacy)
}

#[cfg(feature = "temporary-auth-bypass")]
fn managed_directory_file_inventory(
    root: &Path,
    directory: &Path,
    credential_file_name: &str,
) -> Result<BTreeSet<String>, ResourceManagerError> {
    let metadata = fs::symlink_metadata(directory)
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    if !metadata.is_dir() || metadata_is_link_like(&metadata) {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let canonical = directory
        .canonicalize()
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    if !canonical.starts_with(root) {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let mut files = BTreeSet::new();
    let mut child_count = 0_usize;
    for entry in fs::read_dir(&canonical)
        .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?
    {
        let entry = entry.map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        if metadata_is_link_like(&metadata) {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        child_count = child_count.saturating_add(1);
        if metadata.is_dir() {
            files.extend(managed_directory_file_inventory(
                root,
                &path,
                credential_file_name,
            )?);
        } else if metadata.is_file() {
            let relative = path
                .canonicalize()
                .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?
                .strip_prefix(root)
                .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?
                .to_string_lossy()
                .replace('\\', "/");
            if relative == credential_file_name {
                continue;
            }
            if !files.insert(relative) {
                return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
            }
        } else {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
    }
    if directory != root && child_count == 0 {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    Ok(files)
}

pub fn build_single_file_credential_package(
    request: &SingleFileCredentialPackageRequest,
) -> Result<ResourceCredentialPackage, ResourceManagerError> {
    if request.resource_id == 0
        || request.resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
        || request.size_bytes == 0
        || request.modified_at_unix_ms == Some(0)
        || request.now_unix_ms == 0
    {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let package = ResourceCredentialPackage {
        credential: ResourceCredential {
            schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
            resource_id: request.resource_id,
            credential_revision: 1,
            created_at_unix_ms: request.now_unix_ms,
            updated_at_unix_ms: request.now_unix_ms,
            display_name: request.display_name.clone(),
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry: request.primary_entry.clone(),
            manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
            extensions: BTreeMap::new(),
        },
        manifest: ResourceBoundaryManifest {
            schema_id: "yichen.resource_manifest".to_owned(),
            schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
            resource_id: request.resource_id,
            credential_revision: 1,
            container_relative_root: ".".to_owned(),
            primary_entry: request.primary_entry.clone(),
            entries: vec![ResourceBoundaryEntry {
                relative_ref: request.primary_entry.clone(),
                kind: ResourceBoundaryEntryKind::File,
                media_type: Some(request.media_type.clone()),
                size_bytes: Some(request.size_bytes),
                modified_at_unix_ms: request.modified_at_unix_ms,
            }],
            include_rules: vec![request.primary_entry.clone()],
            exclude_rules: Vec::new(),
            associated_files: Vec::new(),
        },
        extension_metadata: BTreeMap::new(),
    };
    package_files(&package).map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    Ok(package)
}

#[cfg(feature = "temporary-auth-bypass")]
pub fn build_directory_credential_package(
    request: &DirectoryCredentialPackageRequest,
) -> Result<ResourceCredentialPackage, ResourceManagerError> {
    if request.resource_id == 0
        || request.resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
        || request.now_unix_ms == 0
        || request.entries.is_empty()
        || request.entries.iter().any(|entry| entry.size_bytes == 0)
        || request.entries.iter().any(|entry| {
            entry.sha256.len() != 64
                || !entry
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        || request
            .entries
            .windows(2)
            .any(|pair| pair[0].relative_ref >= pair[1].relative_ref)
    {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let mut entries = Vec::with_capacity(request.entries.len() + 1);
    entries.push(ResourceBoundaryEntry {
        relative_ref: ".".to_owned(),
        kind: ResourceBoundaryEntryKind::Directory,
        media_type: None,
        size_bytes: None,
        modified_at_unix_ms: None,
    });
    entries.extend(request.entries.iter().map(|entry| ResourceBoundaryEntry {
        relative_ref: entry.relative_ref.clone(),
        kind: ResourceBoundaryEntryKind::File,
        media_type: entry.media_type.clone(),
        size_bytes: Some(entry.size_bytes),
        modified_at_unix_ms: entry.modified_at_unix_ms,
    }));
    let package = ResourceCredentialPackage {
        credential: ResourceCredential {
            schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
            resource_id: request.resource_id,
            credential_revision: 1,
            created_at_unix_ms: request.now_unix_ms,
            updated_at_unix_ms: request.now_unix_ms,
            display_name: request.display_name.clone(),
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry: ".".to_owned(),
            manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
            extensions: BTreeMap::new(),
        },
        manifest: ResourceBoundaryManifest {
            schema_id: "yichen.resource_manifest".to_owned(),
            schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
            resource_id: request.resource_id,
            credential_revision: 1,
            container_relative_root: ".".to_owned(),
            primary_entry: ".".to_owned(),
            entries,
            include_rules: request
                .entries
                .iter()
                .map(|entry| entry.relative_ref.clone())
                .collect(),
            exclude_rules: Vec::new(),
            associated_files: Vec::new(),
        },
        extension_metadata: BTreeMap::new(),
    };
    package_files(&package).map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
    Ok(package)
}

impl Default for ResourceManagerCredentialAcquirer {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_managed_template_directory(
    output_directory: &Path,
) -> Result<(), ResourceManagerError> {
    if !output_directory.is_absolute() {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    fs::create_dir_all(output_directory)
        .map_err(|_| manager_error(ResourceManagerErrorKind::RootDirectoryUnavailable))?;
    let metadata = fs::symlink_metadata(output_directory)
        .map_err(|_| manager_error(ResourceManagerErrorKind::RootDirectoryUnavailable))?;
    if !metadata.is_dir() || metadata_is_link_like(&metadata) {
        return Err(manager_error(
            ResourceManagerErrorKind::RootDirectoryUnavailable,
        ));
    }
    Ok(())
}

fn regenerate_managed_template_locked(target: &Path) -> Result<(), ResourceManagerError> {
    let package = manager_credential_template_package();
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_file() && !metadata_is_link_like(&metadata) => {
            replace_package(target, &package)
        }
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            write_new_package(target, &package)
        }
        _ => {
            return Err(manager_error(
                ResourceManagerErrorKind::CredentialWriteFailed,
            ));
        }
    }
    .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))
}

/// Returns true only for the reserved, not-yet-claimed manager identity.
#[must_use]
pub const fn is_manager_credential_template(resource: &ResourceManagerResourceInfo) -> bool {
    resource.resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
}

/// Turns one copied blank template into a normal credential with a short file
/// name. The caller owns durable identity reservation/activation.
pub fn claim_manager_credential_template(
    resource: &ResourceManagerResourceInfo,
    new_resource_id: u64,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerError> {
    if resource.validate().is_err()
        || !is_manager_credential_template(resource)
        || new_resource_id == 0
        || new_resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
        || now_unix_ms == 0
    {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let folder = Path::new(&resource.absolute_folder_path);
    let source = validate_explicit_credential_target(resource)?;
    let source = source.as_path();
    let display_name = package_name_for_directory(folder);
    let (target, _locks) = acquire_template_claim_destination(folder, source, new_resource_id)?;
    validate_explicit_credential_stamp(resource, source)?;
    if existing_backup_path(source)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?
        .is_some()
    {
        return Err(manager_error(ResourceManagerErrorKind::CredentialWriteFailed));
    }
    let package = read_package(source)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    if !is_exact_manager_credential_template(&package)
        || package.credential.credential_revision != resource.credential_revision
    {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    let mut claimed = package;
    claimed.credential.resource_id = new_resource_id;
    claimed.credential.created_at_unix_ms = now_unix_ms;
    claimed.credential.updated_at_unix_ms = now_unix_ms;
    claimed.credential.display_name = display_name.clone();
    claimed.manifest.resource_id = new_resource_id;
    if source == target {
        replace_package(source, &claimed)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    } else {
        // Publish first: after interruption the formal credential is still
        // discoverable and wins over an extra blank copy in the same folder.
        write_new_package(&target, &claimed)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
        validate_explicit_credential_stamp(resource, source)?;
        fs::remove_file(source)
            .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    }

    let stamp = credential_stamp(&target)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    let mut next = resource.clone();
    next.resource_id = new_resource_id;
    next.record_revision = next_record_revision(resource.record_revision)?;
    next.package_name = display_name;
    next.credential_absolute_path = absolute_path(&target)?;
    next.credential_file_name = file_name(&target)?;
    next.credential_revision = claimed.credential.credential_revision;
    next.credential_updated_at_unix_ms = now_unix_ms;
    let old_size = next.credential_size_bytes.unwrap_or(0);
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.total_size_bytes = next.total_size_bytes.map(|total| {
        total
            .saturating_sub(old_size)
            .saturating_add(stamp.size_bytes)
    });
    next.status = ResourceManagerIndexStatus::Unindexed;
    next.index_execution = Default::default();
    next.script_facts.total_size_bytes = next.total_size_bytes;
    next.script_facts.folder_modified_at_unix_ms = directory_modified_time(folder).ok().flatten();
    next.llm_semantics = Default::default();
    next.category = None;
    next.keywords.clear();
    next.items.clear();
    next.user_metadata_by_item_id.clear();
    next.icon_descriptors_by_item_id.clear();
    next.information_preview_by_item_id.clear();
    next.stage2_admissions.clear();
    next.item_count = 0;
    next.item_summary.clear();
    next.information_indexed = false;
    next.knowledge_indexed = false;
    next.indexed_at_unix_ms = None;
    next.is_latest = None;
    next.update_detected = None;
    next.validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(next)
}

fn credential_name_reserved(path: &Path) -> Result<bool, ResourceManagerError> {
    credential_destination_is_reserved(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))
}

fn acquire_template_claim_destination(
    folder: &Path,
    source: &Path,
    resource_id: u64,
) -> Result<(PathBuf, Vec<CredentialFileLock>), ResourceManagerError> {
    for attempt in 1..=MAX_CREDENTIAL_NAME_ATTEMPTS {
        let target = folder.join(numbered_credential_file_name(resource_id, attempt));
        let target = if target == source
            || (cfg!(windows)
                && normalized_filesystem_path(&target) == normalized_filesystem_path(source)
                && target.canonicalize().is_ok_and(|path| path == source))
        {
            source.to_path_buf()
        } else {
            target
        };
        if target != source && credential_name_reserved(&target)? {
            continue;
        }
        let locks = acquire_manager_credential_rewrite_locks(source, &target)?;
        if target == source || !credential_name_reserved(&target)? {
            return Ok((target, locks));
        }
    }
    Err(manager_error(ResourceManagerErrorKind::CredentialAlreadyExists))
}

/// Rewrites an imported duplicate credential with its newly reserved numeric
/// identity before the catalog publishes that identity.
pub fn reassign_manager_resource_identity(
    resource: &ResourceManagerResourceInfo,
    new_resource_id: u64,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerError> {
    if resource.validate().is_err()
        || is_manager_credential_template(resource)
        || new_resource_id == 0
        || new_resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
        || now_unix_ms == 0
    {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let path = Path::new(&resource.credential_absolute_path);
    let _locks = acquire_manager_credential_rewrite_locks(path, path)?;
    validate_explicit_credential_stamp(resource, path)?;
    let package = read_package(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    if package.credential.resource_id != resource.resource_id
        || package.credential.credential_revision != resource.credential_revision
    {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    let user_metadata = decode_manager_user_metadata_extension(&package)?;
    let mut reassigned = reassign_imported_package(&package, new_resource_id, now_unix_ms)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    if let Some(mut extension) = user_metadata {
        extension.resource_id = new_resource_id;
        extension.metadata_revision = extension
            .metadata_revision
            .checked_add(1)
            .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
        write_manager_user_metadata_extension(&mut reassigned, &extension)?;
    }
    let mut next = resource.clone();
    next.resource_id = new_resource_id;
    next.record_revision = next_record_revision(resource.record_revision)?;
    next.credential_revision = reassigned.credential.credential_revision;
    next.credential_updated_at_unix_ms = reassigned.credential.updated_at_unix_ms;
    next.status = ResourceManagerIndexStatus::Unindexed;
    next.index_execution = Default::default();
    next.llm_semantics = Default::default();
    next.category = None;
    next.keywords.clear();
    next.items.clear();
    next.user_metadata_by_item_id.clear();
    next.icon_descriptors_by_item_id.clear();
    next.information_preview_by_item_id.clear();
    next.item_count = 0;
    next.item_summary.clear();
    next.information_indexed = false;
    next.knowledge_indexed = false;
    next.artifact_refs.clear();
    next.orphaned_artifacts.clear();
    next.index_document_revision = None;
    next.index_stage = Default::default();
    next.indexed_at_unix_ms = None;
    next.is_latest = None;
    next.update_detected = None;
    restore_embedded_index_projection(&mut next, &reassigned);
    let presentation = project_manager_item_user_metadata(&next, &reassigned)?;
    next.user_metadata_by_item_id = presentation.items.clone();
    next.icon_descriptors_by_item_id = project_manager_item_icon_descriptors(&next, &presentation);
    next.validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;

    replace_package(path, &reassigned)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    let stamp = credential_stamp(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    let old_size = next.credential_size_bytes.unwrap_or(0);
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.total_size_bytes = next.total_size_bytes.map(|total| {
        total
            .saturating_sub(old_size)
            .saturating_add(stamp.size_bytes)
    });
    next.script_facts.total_size_bytes = next.total_size_bytes;
    next.script_facts.folder_modified_at_unix_ms =
        directory_modified_time(Path::new(&next.absolute_folder_path))
            .ok()
            .flatten();
    next.validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(next)
}

/// Updates the package display name without changing the discovered file path.
/// The package revision and catalog projection are prepared together. The
/// caller's index-staging transaction owns the single catalog record revision
/// increment, so this helper intentionally preserves `record_revision`.
pub fn normalize_manager_credential_for_index(
    resource: &ResourceManagerResourceInfo,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerError> {
    if resource.validate().is_err() || now_unix_ms == 0 {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let folder = Path::new(&resource.absolute_folder_path);
    let source = validate_explicit_credential_target(resource)?;
    let source = source.as_path();
    let display_name = package_name_for_directory(folder);
    let _locks = acquire_manager_credential_rewrite_locks(source, source)?;
    validate_explicit_credential_stamp(resource, source)?;
    let mut package = read_package(source)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    if package.credential.resource_id != resource.resource_id
        || package.credential.credential_revision != resource.credential_revision
    {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    if package.credential.display_name == display_name {
        return Ok(resource.clone());
    }

    package.credential.display_name = display_name.clone();
    package.credential.credential_revision = package
        .credential
        .credential_revision
        .checked_add(1)
        .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    package.credential.updated_at_unix_ms = now_unix_ms;
    package.manifest.credential_revision = package.credential.credential_revision;
    let normalized_credential_revision = package.credential.credential_revision;
    rebind_package_index_document(&mut package, &display_name, normalized_credential_revision)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;

    replace_package(source, &package)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;

    let stamp = credential_stamp(source)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    let mut next = resource.clone();
    next.package_name = display_name;
    next.credential_revision = package.credential.credential_revision;
    next.credential_updated_at_unix_ms = now_unix_ms;
    let old_size = next.credential_size_bytes.unwrap_or(0);
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.total_size_bytes = next.total_size_bytes.map(|total| {
        total
            .saturating_sub(old_size)
            .saturating_add(stamp.size_bytes)
    });
    next.script_facts.total_size_bytes = next.total_size_bytes;
    next.script_facts.folder_modified_at_unix_ms = directory_modified_time(folder).ok().flatten();
    restore_embedded_index_projection(&mut next, &package);
    next.validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(next)
}

/// Reads the user-authored item presentation sidecar from the authoritative
/// credential. This is intentionally separate from catalog refresh so opening
/// a list never expands every YCR archive.
pub fn read_manager_item_user_metadata(
    resource: &ResourceManagerResourceInfo,
) -> Result<BTreeMap<String, ResourceManagerItemUserMetadata>, ResourceManagerError> {
    Ok(read_manager_item_user_metadata_projection(resource)?.items)
}

pub fn read_manager_item_user_metadata_projection(
    resource: &ResourceManagerResourceInfo,
) -> Result<ResourceManagerUserMetadataProjection, ResourceManagerError> {
    if resource.validate().is_err() {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let path = validate_explicit_credential_target(resource)?;
    let package = read_package(&path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?;
    validate_manager_package_identity(resource, &package)?;
    project_manager_item_user_metadata(resource, &package)
}

/// Replaces one formal item's user-authored presentation with file-stamp and
/// credential-revision CAS. The sidecar advances its own revision; the formal
/// credential/index revision stays unchanged so presentation edits do not
/// invalidate Stage 2 or Stage 3 source identities.
pub fn update_manager_item_user_metadata(
    resource: &ResourceManagerResourceInfo,
    item_id: &str,
    expected_credential_revision: u64,
    user_metadata: &ResourceManagerItemUserMetadata,
    now_unix_ms: u64,
) -> Result<
    (
        ResourceManagerResourceInfo,
        BTreeMap<String, ResourceManagerItemUserMetadata>,
        u64,
        bool,
    ),
    ResourceManagerError,
> {
    if resource.validate().is_err()
        || user_metadata.validate().is_err()
        || user_metadata
            .icon_source_path
            .as_deref()
            .is_some_and(|path| !valid_icon_source_path(path))
        || expected_credential_revision == 0
        || expected_credential_revision != resource.credential_revision
        || now_unix_ms == 0
        || !resource.items.iter().any(|item| item.item_id == item_id)
    {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    let path = Path::new(&resource.credential_absolute_path);
    let _locks = acquire_manager_credential_rewrite_locks(path, path)?;
    validate_explicit_credential_stamp(resource, path)?;
    let mut package = read_package(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    validate_manager_package_identity(resource, &package)?;

    let mut extension = decode_manager_user_metadata_extension(&package)?.unwrap_or_else(|| {
        ResourceManagerUserMetadataExtension {
            schema_id: RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_MANAGER_USER_METADATA_SCHEMA_VERSION,
            resource_id: resource.resource_id,
            metadata_revision: 0,
            items: BTreeMap::new(),
        }
    });
    let formal_item_ids = resource
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    extension
        .items
        .retain(|stored_item_id, _| formal_item_ids.contains(stored_item_id.as_str()));
    let previous = extension.items.get(item_id);
    let changed = if user_metadata.is_empty() {
        previous.is_some()
    } else {
        previous != Some(user_metadata)
    };
    if !changed {
        return Ok((
            resource.clone(),
            extension.items,
            extension.metadata_revision,
            false,
        ));
    }
    if user_metadata.is_empty() {
        extension.items.remove(item_id);
    } else {
        extension
            .items
            .insert(item_id.to_owned(), user_metadata.clone());
    }
    extension.metadata_revision = extension
        .metadata_revision
        .checked_add(1)
        .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    extension.schema_version = RESOURCE_MANAGER_USER_METADATA_SCHEMA_VERSION;
    write_manager_user_metadata_extension(&mut package, &extension)?;
    replace_package(path, &package)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;

    let stamp = credential_stamp(path)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    let mut next = resource.clone();
    let old_size = next.credential_size_bytes.unwrap_or(0);
    next.credential_modified_at_unix_ms = stamp.modified_at_unix_ms;
    next.credential_size_bytes = Some(stamp.size_bytes);
    next.total_size_bytes = next.total_size_bytes.map(|total| {
        total
            .saturating_sub(old_size)
            .saturating_add(stamp.size_bytes)
    });
    next.script_facts.total_size_bytes = next.total_size_bytes;
    next.script_facts.folder_modified_at_unix_ms =
        directory_modified_time(Path::new(&next.absolute_folder_path))
            .ok()
            .flatten();
    next.user_metadata_by_item_id = extension.items.clone();
    next.icon_descriptors_by_item_id = project_manager_item_icon_descriptors(
        &next,
        &ResourceManagerUserMetadataProjection {
            presentation_revision: extension.metadata_revision,
            items: extension.items.clone(),
        },
    );
    next.validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok((next, extension.items, extension.metadata_revision, true))
}

fn validate_manager_package_identity(
    resource: &ResourceManagerResourceInfo,
    package: &ResourceCredentialPackage,
) -> Result<(), ResourceManagerError> {
    if package.credential.resource_id != resource.resource_id
        || package.credential.credential_revision != resource.credential_revision
    {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    Ok(())
}

fn decode_manager_user_metadata_extension(
    package: &ResourceCredentialPackage,
) -> Result<Option<ResourceManagerUserMetadataExtension>, ResourceManagerError> {
    let declaration = package
        .credential
        .extensions
        .get(RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE);
    let bytes = package
        .extension_metadata
        .get(RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE);
    let (Some(declaration), Some(bytes)) = (declaration, bytes) else {
        return if declaration.is_none() && bytes.is_none() {
            Ok(None)
        } else {
            Err(manager_error(
                ResourceManagerErrorKind::ResultIntegrityFailure,
            ))
        };
    };
    if declaration.metadata_ref != RESOURCE_MANAGER_USER_METADATA_EXTENSION_REF
        || declaration.schema_ref.as_deref() != Some(RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID)
        || declaration.size_bytes != bytes.len() as u64
    {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    let extension = match serde_json::from_slice::<ResourceManagerUserMetadataExtension>(bytes) {
        Ok(extension) => extension,
        Err(_) => decode_legacy_manager_user_metadata_extension(bytes)?,
    };
    if extension.schema_id != RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID
        || !matches!(
            extension.schema_version,
            1 | RESOURCE_MANAGER_USER_METADATA_SCHEMA_VERSION
        )
        || extension.resource_id != package.credential.resource_id
        || extension.metadata_revision == 0
        || extension.items.len() > yichen_contracts::RESOURCE_MANAGER_MAX_ITEMS
        || extension.items.iter().any(|(item_id, metadata)| {
            item_id.is_empty()
                || item_id.len() > 128
                || !item_id.is_ascii()
                || item_id.chars().any(char::is_whitespace)
                || item_id.contains(['/', '\\'])
                || metadata.is_empty()
                || metadata.validate().is_err()
        })
    {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    Ok(Some(extension))
}

pub(crate) fn project_manager_item_user_metadata(
    resource: &ResourceManagerResourceInfo,
    package: &ResourceCredentialPackage,
) -> Result<ResourceManagerUserMetadataProjection, ResourceManagerError> {
    let (presentation_revision, mut items) = decode_manager_user_metadata_extension(package)?
        .map_or_else(
            || (0, BTreeMap::new()),
            |extension| (extension.metadata_revision, extension.items),
        );
    let item_ids = resource
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    items.retain(|item_id, _| item_ids.contains(item_id.as_str()));
    Ok(ResourceManagerUserMetadataProjection {
        presentation_revision,
        items,
    })
}

pub(crate) fn merge_manager_item_icon_sources_by_relative_path(
    package: &mut ResourceCredentialPackage,
    resource_id: u64,
    items: &[yichen_contracts::ResourceManagerResourceItem],
    icon_source_paths_by_relative_path: &BTreeMap<String, Option<String>>,
) -> Result<(ResourceManagerUserMetadataProjection, bool), ResourceManagerError> {
    let mut extension = decode_manager_user_metadata_extension(package)?.unwrap_or_else(|| {
        ResourceManagerUserMetadataExtension {
            schema_id: RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_MANAGER_USER_METADATA_SCHEMA_VERSION,
            resource_id,
            metadata_revision: 0,
            items: BTreeMap::new(),
        }
    });
    if extension.resource_id != resource_id {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    let item_ids = items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    extension
        .items
        .retain(|item_id, _| item_ids.contains(item_id.as_str()));

    let mut changed = false;
    for (relative_path, icon_source_path) in icon_source_paths_by_relative_path {
        if icon_source_path
            .as_deref()
            .is_some_and(|path| !valid_icon_source_path(path))
        {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        let item_id = items
            .iter()
            .find(|item| {
                item.source_refs.iter().any(|source| {
                    source.role == "resource_boundary" && source.relative_ref == *relative_path
                })
            })
            .map(|item| item.item_id.clone())
            .ok_or_else(|| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        let metadata = extension.items.entry(item_id.clone()).or_default();
        if metadata.icon_source_path != *icon_source_path {
            metadata.icon_source_path.clone_from(icon_source_path);
            changed = true;
        }
        if metadata.is_empty() {
            extension.items.remove(&item_id);
        }
    }
    if changed {
        extension.metadata_revision = extension
            .metadata_revision
            .checked_add(1)
            .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
        extension.schema_version = RESOURCE_MANAGER_USER_METADATA_SCHEMA_VERSION;
        write_manager_user_metadata_extension(package, &extension)?;
    }
    Ok((
        ResourceManagerUserMetadataProjection {
            presentation_revision: extension.metadata_revision,
            items: extension.items,
        },
        changed,
    ))
}

fn decode_legacy_manager_user_metadata_extension(
    bytes: &[u8],
) -> Result<ResourceManagerUserMetadataExtension, ResourceManagerError> {
    let legacy: LegacyResourceManagerUserMetadataExtension = serde_json::from_slice(bytes)
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    let items = legacy
        .items
        .into_iter()
        .filter_map(|(item_id, metadata)| {
            let icon_source_path = metadata.icon_source_path.or_else(|| {
                metadata
                    .icon_ref
                    .filter(|value| valid_icon_source_path(value))
            });
            let upgraded = ResourceManagerItemUserMetadata {
                display_name: metadata.display_name,
                tags: metadata.tags,
                icon_source_path,
            };
            (!upgraded.is_empty()).then_some((item_id, upgraded))
        })
        .collect();
    Ok(ResourceManagerUserMetadataExtension {
        schema_id: legacy.schema_id,
        schema_version: legacy.schema_version,
        resource_id: legacy.resource_id,
        metadata_revision: legacy.metadata_revision,
        items,
    })
}

fn valid_icon_source_path(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute()
        && value.len() <= 4096
        && !value.contains('\0')
        && icon_media_type(path).is_some()
}

#[must_use]
pub fn icon_media_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

fn write_manager_user_metadata_extension(
    package: &mut ResourceCredentialPackage,
    extension: &ResourceManagerUserMetadataExtension,
) -> Result<(), ResourceManagerError> {
    if extension.items.is_empty() && extension.metadata_revision == 0 {
        package
            .credential
            .extensions
            .remove(RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE);
        package
            .extension_metadata
            .remove(RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE);
        return Ok(());
    }
    let encoded = serde_json::to_vec(extension)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?;
    if encoded.len() as u64 > yichen_contracts::RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    package.credential.extensions.insert(
        RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE.to_owned(),
        ResourceExtensionDeclaration {
            metadata_ref: RESOURCE_MANAGER_USER_METADATA_EXTENSION_REF.to_owned(),
            schema_ref: Some(RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID.to_owned()),
            size_bytes: encoded.len() as u64,
        },
    );
    package.extension_metadata.insert(
        RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE.to_owned(),
        encoded,
    );
    Ok(())
}

pub(crate) fn resource_allows_invalid_credential_delete(
    resource: &ResourceManagerResourceInfo,
) -> bool {
    resource
        .source_issue
        .is_some_and(|issue| !issue.is_missing())
        || resource.index_execution.last_feedback_code.as_deref()
            == Some(RESOURCE_INDEX_DOCUMENT_INVALID_FEEDBACK)
}

pub(crate) fn resource_allows_invalid_credential_overwrite(
    resource: &ResourceManagerResourceInfo,
) -> bool {
    resource_allows_invalid_credential_delete(resource)
        && resource.source_issue != Some(ResourceManagerSourceIssue::CredentialVersionUnsupported)
}

pub(crate) fn validate_explicit_credential_target(
    resource: &ResourceManagerResourceInfo,
) -> Result<PathBuf, ResourceManagerError> {
    let target = PathBuf::from(&resource.credential_absolute_path);
    if !target.is_absolute()
        || target.parent() != Some(Path::new(&resource.absolute_folder_path))
        || !target
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ycr"))
    {
        return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
    }
    validate_explicit_credential_stamp(resource, &target)?;
    Ok(target)
}

fn validate_explicit_credential_stamp(
    resource: &ResourceManagerResourceInfo,
    target: &Path,
) -> Result<(), ResourceManagerError> {
    let current = credential_stamp(target)
        .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialSourceChanged))?;
    if resource.credential_size_bytes != Some(current.size_bytes)
        || resource.credential_modified_at_unix_ms != current.modified_at_unix_ms
    {
        return Err(manager_error(
            ResourceManagerErrorKind::CredentialSourceChanged,
        ));
    }
    Ok(())
}

fn normalized_filesystem_path(path: &Path) -> String {
    if cfg!(windows) {
        path.to_string_lossy().replace('\\', "/").to_lowercase()
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn acquire_manager_credential_rewrite_locks(
    source: &Path,
    target: &Path,
) -> Result<Vec<CredentialFileLock>, ResourceManagerError> {
    let mut paths = vec![source.to_path_buf()];
    if normalized_filesystem_path(source) != normalized_filesystem_path(target) {
        paths.push(target.to_path_buf());
    }
    paths.sort_by_key(|path| normalized_filesystem_path(path));

    let mut locks = Vec::with_capacity(paths.len());
    for path in paths {
        locks.push(
            CredentialFileLock::acquire(&path)
                .map_err(|_| manager_error(ResourceManagerErrorKind::CredentialWriteFailed))?,
        );
    }
    Ok(locks)
}

pub struct ResourceManagerDiscovery<'a> {
    registry: &'a ControlledFileRegistry,
}

impl<'a> ResourceManagerDiscovery<'a> {
    #[must_use]
    pub const fn new(registry: &'a ControlledFileRegistry) -> Self {
        Self { registry }
    }

    pub fn scan(
        &self,
        request: &ResourceManagerScanRequest,
        scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerScanReport, ResourceManagerError> {
        request
            .validate()
            .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        if now_unix_ms == 0 {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        let root = self
            .registry
            .resolve(
                &request.directory_reference_id,
                scope,
                FileReferenceCapability::Enumerate,
                now_unix_ms,
            )
            .map_err(|_| manager_error(ResourceManagerErrorKind::DirectoryReferenceRejected))?;
        if root.kind() != FileReferenceKind::Directory {
            return Err(manager_error(
                ResourceManagerErrorKind::DirectoryReferenceRejected,
            ));
        }
        discover(root.as_path(), now_unix_ms)
    }

    /// Compatibility wrapper. Refresh is intentionally independent from the
    /// selected scan root and only touches persisted absolute credential paths.
    pub fn refresh_known(
        &self,
        request: &ResourceManagerScanRequest,
        known_resources: &[ResourceManagerResourceInfo],
        _scope: &FileAccessScope,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerScanReport, ResourceManagerError> {
        request
            .validate()
            .map_err(|_| manager_error(ResourceManagerErrorKind::InvalidRequest))?;
        self.refresh_known_catalog(known_resources, now_unix_ms)
    }

    pub fn refresh_known_catalog(
        &self,
        known_resources: &[ResourceManagerResourceInfo],
        now_unix_ms: u64,
    ) -> Result<ResourceManagerScanReport, ResourceManagerError> {
        if now_unix_ms == 0
            || known_resources
                .iter()
                .any(|resource| resource.validate().is_err())
            || known_resources
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(manager_error(ResourceManagerErrorKind::InvalidRequest));
        }
        refresh_known_resources(known_resources, now_unix_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceManagerErrorKind {
    InvalidRequest,
    DirectoryReferenceRejected,
    RootDirectoryUnavailable,
    CredentialAlreadyExists,
    CredentialActionNotAllowed,
    CredentialSourceChanged,
    CredentialDeleteFailed,
    CredentialWriteFailed,
    IdentityStoreUnavailable,
    ResultIntegrityFailure,
}

pub struct ResourceManagerError {
    kind: ResourceManagerErrorKind,
}

impl ResourceManagerError {
    #[must_use]
    pub const fn kind(&self) -> ResourceManagerErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceManagerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceManagerError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceManagerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen resource manager error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceManagerError {}

struct PendingResource {
    resource: ResourceManagerResourceInfo,
    total_size_bytes: u64,
    incomplete: bool,
}

struct DirectoryEntryMetadata {
    path: PathBuf,
    file_type: fs::FileType,
    size_bytes: u64,
}

fn discover(
    root: &Path,
    now_unix_ms: u64,
) -> Result<ResourceManagerScanReport, ResourceManagerError> {
    let root_metadata = fs::symlink_metadata(root)
        .map_err(|_| manager_error(ResourceManagerErrorKind::RootDirectoryUnavailable))?;
    if !root_metadata.is_dir() || root_metadata.file_type().is_symlink() {
        return Err(manager_error(
            ResourceManagerErrorKind::RootDirectoryUnavailable,
        ));
    }

    let mut scanned_directory_count = 0_u64;
    let mut credential_candidate_count = 0_u64;
    let mut rejected_credential_count = 0_u64;
    let mut source_rejections = Vec::new();
    let mut scan_issue_count = 0_u64;
    let mut pending = Vec::<PendingResource>::new();
    let mut stack = vec![(root.to_path_buf(), Vec::<usize>::new(), true)];

    while let Some((directory, inherited_resources, is_root)) = stack.pop() {
        let directory_metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => metadata,
            Ok(_) => continue,
            Err(_) if is_root => {
                return Err(manager_error(
                    ResourceManagerErrorKind::RootDirectoryUnavailable,
                ));
            }
            Err(_) => {
                mark_incomplete(&mut pending, &inherited_resources);
                scan_issue_count = scan_issue_count.saturating_add(1);
                continue;
            }
        };
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) if is_root => {
                return Err(manager_error(
                    ResourceManagerErrorKind::RootDirectoryUnavailable,
                ));
            }
            Err(_) => {
                mark_incomplete(&mut pending, &inherited_resources);
                scan_issue_count = scan_issue_count.saturating_add(1);
                continue;
            }
        };
        scanned_directory_count = scanned_directory_count.saturating_add(1);

        let mut metadata_entries = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    mark_incomplete(&mut pending, &inherited_resources);
                    scan_issue_count = scan_issue_count.saturating_add(1);
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    mark_incomplete(&mut pending, &inherited_resources);
                    scan_issue_count = scan_issue_count.saturating_add(1);
                    continue;
                }
            };
            if file_type.is_symlink() {
                continue;
            }
            let size_bytes = if file_type.is_file() {
                match entry.metadata() {
                    Ok(metadata) => metadata.len(),
                    Err(_) => {
                        mark_incomplete(&mut pending, &inherited_resources);
                        scan_issue_count = scan_issue_count.saturating_add(1);
                        continue;
                    }
                }
            } else {
                0
            };
            metadata_entries.push(DirectoryEntryMetadata {
                path: entry.path(),
                file_type,
                size_bytes,
            });
        }
        metadata_entries.sort_by(|left, right| left.path.cmp(&right.path));

        let mut active_resources = inherited_resources;
        for entry in &metadata_entries {
            if !entry.file_type.is_file() || !is_credential_candidate(&entry.path) {
                continue;
            }
            credential_candidate_count = credential_candidate_count.saturating_add(1);
            match read_discovered_resource(
                &entry.path,
                now_unix_ms,
                Some(modified_time_from_metadata(&directory_metadata)),
            ) {
                Ok(resource) => {
                    let index = pending.len();
                    pending.push(PendingResource {
                        resource,
                        total_size_bytes: 0,
                        incomplete: false,
                    });
                    active_resources.push(index);
                }
                Err(issue) => {
                    rejected_credential_count = rejected_credential_count.saturating_add(1);
                    record_credential_rejection(&mut source_rejections, issue);
                }
            }
        }

        for entry in &metadata_entries {
            if entry.file_type.is_file() {
                for index in &active_resources {
                    if let Some(resource) = pending.get_mut(*index) {
                        resource.total_size_bytes =
                            resource.total_size_bytes.saturating_add(entry.size_bytes);
                    }
                }
            }
        }
        for entry in metadata_entries.into_iter().rev() {
            if entry.file_type.is_dir() {
                stack.push((entry.path, active_resources.clone(), false));
            }
        }
    }

    let mut resources = pending
        .into_iter()
        .map(|mut pending| {
            pending.resource.total_size_bytes = Some(pending.total_size_bytes);
            pending.resource.script_facts.total_size_bytes = Some(pending.total_size_bytes);
            pending.resource.script_facts.completeness = if pending.incomplete {
                ResourceManagerFactCompleteness::Partial
            } else {
                ResourceManagerFactCompleteness::Complete
            };
            pending.resource
        })
        .collect::<Vec<_>>();
    resources.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
    let changed_resource_count = resources.len() as u64;
    let report = ResourceManagerScanReport {
        scanned_directory_count,
        credential_candidate_count,
        rejected_credential_count,
        scan_issue_count,
        changed_resource_count,
        unchanged_resource_count: 0,
        import_diagnostics: Some(ResourceManagerImportDiagnostics {
            candidate_credential_count: credential_candidate_count,
            accepted_credential_count: changed_resource_count,
            source_rejections,
            protected_template_count: 0,
            duplicate_credential_count: 0,
        }),
        resources,
    };
    report
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(report)
}

fn mark_incomplete(resources: &mut [PendingResource], indices: &[usize]) {
    for index in indices {
        if let Some(resource) = resources.get_mut(*index) {
            resource.incomplete = true;
        }
    }
}

fn record_credential_rejection(
    rejections: &mut Vec<ResourceManagerCredentialRejection>,
    issue: ResourceManagerSourceIssue,
) {
    if let Some(rejection) = rejections.iter_mut().find(|rejection| rejection.issue == issue) {
        rejection.count = rejection.count.saturating_add(1);
    } else {
        rejections.push(ResourceManagerCredentialRejection { issue, count: 1 });
    }
}

fn read_discovered_resource(
    credential_path: &Path,
    now_unix_ms: u64,
    folder_modified_at_unix_ms: Option<Option<u64>>,
) -> Result<ResourceManagerResourceInfo, ResourceManagerSourceIssue> {
    let metadata = fs::symlink_metadata(credential_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ResourceManagerSourceIssue::CredentialMissing
        } else {
            ResourceManagerSourceIssue::SourceUnreadable
        }
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(ResourceManagerSourceIssue::CredentialNotRecognized);
    }
    if metadata.len() == 0 {
        return Err(ResourceManagerSourceIssue::CredentialEmpty);
    }
    let package = read_package(credential_path)
        .map_err(|error| source_issue_for_credential_error(error.kind()))?;
    if package.credential.resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
        && !is_exact_manager_credential_template(&package)
    {
        return Err(ResourceManagerSourceIssue::CredentialContentInvalid);
    }
    let container = credential_path.parent().ok_or(ResourceManagerSourceIssue::CredentialInvalid)?;
    let folder_modified_at_unix_ms =
        folder_modified_at_unix_ms.unwrap_or_else(|| modified_time(container));
    resource_info(
        &package,
        container,
        credential_path,
        Some(CredentialStamp {
            modified_at_unix_ms: modified_time_from_metadata(&metadata),
            size_bytes: metadata.len(),
        }),
        None,
        folder_modified_at_unix_ms,
        now_unix_ms,
        ResourceManagerFactCompleteness::Partial,
    )
    .map_err(|_| ResourceManagerSourceIssue::CredentialInvalid)
}

fn refresh_known_resources(
    known_resources: &[ResourceManagerResourceInfo],
    now_unix_ms: u64,
) -> Result<ResourceManagerScanReport, ResourceManagerError> {
    refresh_known_resources_with_reader(known_resources, now_unix_ms, |known, path, now| {
        read_refreshed_resource(known, path, now)
    })
}

pub fn refresh_manager_known_resource(
    known: &ResourceManagerResourceInfo,
    now_unix_ms: u64,
) -> Result<Option<ResourceManagerResourceInfo>, ResourceManagerError> {
    let mut report = refresh_known_resources(std::slice::from_ref(known), now_unix_ms)?;
    Ok(report.resources.pop())
}

pub fn read_manager_resource_at_credential_path(
    credential_path: &Path,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerSourceIssue> {
    let container = credential_path
        .parent()
        .ok_or(ResourceManagerSourceIssue::CredentialInvalid)?;
    let folder_modified_at_unix_ms = directory_modified_time(container)?;
    let metadata = fs::symlink_metadata(credential_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ResourceManagerSourceIssue::CredentialMissing
        } else {
            ResourceManagerSourceIssue::SourceUnreadable
        }
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(ResourceManagerSourceIssue::CredentialEmpty);
    }
    let package = read_package(credential_path)
        .map_err(|error| source_issue_for_credential_error(error.kind()))?;
    if package.credential.resource_id == RESOURCE_CREDENTIAL_TEMPLATE_ID
        && !is_exact_manager_credential_template(&package)
    {
        return Err(ResourceManagerSourceIssue::CredentialContentInvalid);
    }
    resource_info(
        &package,
        container,
        credential_path,
        Some(CredentialStamp {
            modified_at_unix_ms: modified_time_from_metadata(&metadata),
            size_bytes: metadata.len(),
        }),
        None,
        folder_modified_at_unix_ms,
        now_unix_ms,
        ResourceManagerFactCompleteness::Partial,
    )
    .map_err(|_| ResourceManagerSourceIssue::CredentialInvalid)
}

fn refresh_known_resources_with_reader<F>(
    known_resources: &[ResourceManagerResourceInfo],
    now_unix_ms: u64,
    mut read_resource: F,
) -> Result<ResourceManagerScanReport, ResourceManagerError>
where
    F: FnMut(
        &ResourceManagerResourceInfo,
        &Path,
        u64,
    ) -> Result<ResourceManagerResourceInfo, ResourceManagerSourceIssue>,
{
    let mut resources = Vec::with_capacity(known_resources.len());
    let mut unavailable = 0_u64;
    let mut changed = 0_u64;
    let mut unchanged = 0_u64;
    for known in known_resources {
        if index_status_is_active(known.status) {
            resources.push(known.clone());
            unchanged = unchanged.saturating_add(1);
            continue;
        }
        let credential_path = Path::new(&known.credential_absolute_path);
        let current_credential_stamp = credential_stamp(credential_path);
        let current_folder_modified_at =
            directory_modified_time(Path::new(&known.absolute_folder_path));
        let source_issue = current_folder_modified_at
            .as_ref()
            .err()
            .copied()
            .or_else(|| current_credential_stamp.as_ref().err().copied());
        if let Some(source_issue) = source_issue {
            if source_issue.is_missing() {
                unavailable = unavailable.saturating_add(1);
                continue;
            }
            let credential_stamp = current_credential_stamp.ok();
            let folder_modified_at_unix_ms = current_folder_modified_at.ok().flatten();
            let (retained, retained_changed) = retain_with_source_issue(
                known,
                source_issue,
                credential_stamp,
                folder_modified_at_unix_ms,
                now_unix_ms,
            )?;
            resources.push(retained);
            if retained_changed {
                changed = changed.saturating_add(1);
            } else {
                unchanged = unchanged.saturating_add(1);
            }
            unavailable = unavailable.saturating_add(1);
            continue;
        }
        let current_stamp =
            current_credential_stamp.expect("successful credential probe has a stamp");
        let folder_modified_at_unix_ms =
            current_folder_modified_at.expect("successful container probe has a timestamp");
        if known
            .source_issue
            .is_some_and(stable_credential_source_issue)
            && credential_stamp_matches_resource(current_stamp, known)
            && known.script_facts.folder_modified_at_unix_ms == folder_modified_at_unix_ms
        {
            resources.push(known.clone());
            unchanged = unchanged.saturating_add(1);
            unavailable = unavailable.saturating_add(1);
            continue;
        }
        if known.source_issue.is_none()
            && credential_stamp_matches_resource(current_stamp, known)
            && !catalog_projection_needs_hydration(known)
        {
            let (refreshed, resource_changed) = refresh_unchanged_credential_metadata(
                known,
                folder_modified_at_unix_ms,
                now_unix_ms,
            )?;
            resources.push(refreshed);
            if resource_changed {
                changed = changed.saturating_add(1);
            } else {
                unchanged = unchanged.saturating_add(1);
            }
            continue;
        }
        match read_resource(known, credential_path, now_unix_ms) {
            Ok(refreshed) => {
                let resource_changed = refreshed != *known;
                resources.push(refreshed);
                if resource_changed {
                    changed = changed.saturating_add(1);
                } else {
                    unchanged = unchanged.saturating_add(1);
                }
            }
            Err(source_issue) => {
                let (retained, retained_changed) = retain_with_source_issue(
                    known,
                    source_issue,
                    Some(current_stamp),
                    folder_modified_at_unix_ms,
                    now_unix_ms,
                )?;
                resources.push(retained);
                unavailable = unavailable.saturating_add(1);
                if retained_changed {
                    changed = changed.saturating_add(1);
                } else {
                    unchanged = unchanged.saturating_add(1);
                }
            }
        }
    }
    resources.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
    let credential_candidate_count = resources.len() as u64;
    let report = ResourceManagerScanReport {
        scanned_directory_count: 0,
        credential_candidate_count,
        rejected_credential_count: 0,
        import_diagnostics: None,
        scan_issue_count: unavailable,
        changed_resource_count: changed,
        unchanged_resource_count: unchanged,
        resources,
    };
    report
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(report)
}

const fn stable_credential_source_issue(issue: ResourceManagerSourceIssue) -> bool {
    !matches!(
        issue,
        ResourceManagerSourceIssue::CredentialMissing
            | ResourceManagerSourceIssue::ContainerMissing
            | ResourceManagerSourceIssue::SourceUnreadable
    )
}

const fn index_status_is_active(status: ResourceManagerIndexStatus) -> bool {
    matches!(
        status,
        ResourceManagerIndexStatus::WaitingForChannel
            | ResourceManagerIndexStatus::Indexing
            | ResourceManagerIndexStatus::Updating
    )
}

fn credential_stamp_matches_resource(
    current: CredentialStamp,
    known: &ResourceManagerResourceInfo,
) -> bool {
    known.credential_modified_at_unix_ms == current.modified_at_unix_ms
        && known.credential_size_bytes == Some(current.size_bytes)
}

fn catalog_projection_needs_hydration(known: &ResourceManagerResourceInfo) -> bool {
    known.index_document_revision.is_some()
        && ((known.status == ResourceManagerIndexStatus::Unindexed && known.items.is_empty())
            || (!known.items.is_empty() && known.stage2_admissions.is_empty()))
}

fn refresh_unchanged_credential_metadata(
    known: &ResourceManagerResourceInfo,
    folder_modified_at_unix_ms: Option<u64>,
    now_unix_ms: u64,
) -> Result<(ResourceManagerResourceInfo, bool), ResourceManagerError> {
    if known.script_facts.folder_modified_at_unix_ms == folder_modified_at_unix_ms {
        return Ok((known.clone(), false));
    }

    let mut refreshed = known.clone();
    refreshed.record_revision = next_record_revision(known.record_revision)?;
    refreshed.script_facts.folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    refreshed.script_facts.observed_at_unix_ms = now_unix_ms;
    reconcile_index_freshness(known, &mut refreshed);
    refreshed.is_latest = refreshed
        .script_facts
        .indexed_folder_modified_at_unix_ms
        .zip(folder_modified_at_unix_ms)
        .map(|(indexed, current)| indexed == current);
    if refreshed.status == ResourceManagerIndexStatus::Indexed && refreshed.is_latest == Some(false)
    {
        refreshed.status = ResourceManagerIndexStatus::UpdatePending;
    }
    if refreshed.status == ResourceManagerIndexStatus::UpdatePending {
        refreshed.update_detected = Some(true);
    }
    refreshed
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok((refreshed, true))
}

pub(crate) fn read_refreshed_resource(
    known: &ResourceManagerResourceInfo,
    credential_path: &Path,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerSourceIssue> {
    read_refreshed_resource_from_disk(known, credential_path, now_unix_ms)
}

/// Rebuilds the catalog projection while the caller already owns the YCR
/// lock. Invalid-credential replacement uses this after its atomic file write;
/// reacquiring the same non-reentrant lock would misclassify the new file.
pub(crate) fn read_refreshed_resource_under_credential_lock(
    known: &ResourceManagerResourceInfo,
    credential_path: &Path,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerSourceIssue> {
    read_refreshed_resource_from_disk(known, credential_path, now_unix_ms)
}

fn read_refreshed_resource_from_disk(
    known: &ResourceManagerResourceInfo,
    credential_path: &Path,
    now_unix_ms: u64,
) -> Result<ResourceManagerResourceInfo, ResourceManagerSourceIssue> {
    let metadata = fs::symlink_metadata(credential_path)
        .map_err(|_| ResourceManagerSourceIssue::SourceUnreadable)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(ResourceManagerSourceIssue::CredentialEmpty);
    }
    let package = read_package(credential_path)
        .map_err(|error| source_issue_for_credential_error(error.kind()))?;
    if package.credential.resource_id != known.resource_id {
        return Err(ResourceManagerSourceIssue::CredentialContentInvalid);
    }
    let container = credential_path
        .parent()
        .ok_or(ResourceManagerSourceIssue::CredentialInvalid)?;
    let mut refreshed = resource_info(
        &package,
        container,
        credential_path,
        Some(CredentialStamp {
            modified_at_unix_ms: modified_time_from_metadata(&metadata),
            size_bytes: metadata.len(),
        }),
        known.total_size_bytes,
        modified_time(container),
        now_unix_ms,
        known.script_facts.completeness,
    )
    .map_err(|_| ResourceManagerSourceIssue::CredentialInvalid)?;
    refreshed.entry_id = known.entry_id.clone();
    refreshed.record_revision = known
        .record_revision
        .checked_add(1)
        .ok_or(ResourceManagerSourceIssue::CredentialInvalid)?;
    refreshed.source_issue = None;
    if manager_resource_snapshot_matches(known, &refreshed)
        && !unknown_index_freshness_needs_reconciliation(known, &refreshed)
    {
        return Ok(known.clone());
    }

    if persistent_index_projection_matches(known, &refreshed) {
        refreshed.index_execution = known.index_execution.clone();
        refreshed.status = if known.status == ResourceManagerIndexStatus::Unavailable {
            restored_index_status(&refreshed)
        } else {
            known.status
        };
        reconcile_index_freshness(known, &mut refreshed);
        refreshed.is_latest = refreshed
            .script_facts
            .indexed_folder_modified_at_unix_ms
            .zip(refreshed.script_facts.folder_modified_at_unix_ms)
            .map(|(indexed, current)| indexed == current);
        if refreshed.status == ResourceManagerIndexStatus::Indexed
            && refreshed.is_latest == Some(false)
        {
            refreshed.status = ResourceManagerIndexStatus::UpdatePending;
        }
        refreshed.update_detected = match refreshed.status {
            ResourceManagerIndexStatus::UpdatePending => Some(true),
            _ => refreshed.update_detected.or(known.update_detected),
        };
    }
    refreshed
        .validate()
        .map_err(|_| ResourceManagerSourceIssue::CredentialInvalid)?;
    Ok(refreshed)
}

const fn source_issue_for_credential_error(
    kind: ResourceCredentialErrorKind,
) -> ResourceManagerSourceIssue {
    match kind {
        ResourceCredentialErrorKind::IoFailure
        | ResourceCredentialErrorKind::ReferenceRejected
        | ResourceCredentialErrorKind::WriteLocked => ResourceManagerSourceIssue::SourceUnreadable,
        ResourceCredentialErrorKind::NotCredentialFile => {
            ResourceManagerSourceIssue::CredentialNotRecognized
        }
        ResourceCredentialErrorKind::ArchiveTooLarge => {
            ResourceManagerSourceIssue::CredentialArchiveTooLarge
        }
        ResourceCredentialErrorKind::ArchiveStructureInvalid => {
            ResourceManagerSourceIssue::CredentialArchiveInvalid
        }
        ResourceCredentialErrorKind::ChecksumMismatch => {
            ResourceManagerSourceIssue::CredentialChecksumMismatch
        }
        ResourceCredentialErrorKind::UnsupportedVersion => {
            ResourceManagerSourceIssue::CredentialVersionUnsupported
        }
        ResourceCredentialErrorKind::InvalidPackage => {
            ResourceManagerSourceIssue::CredentialContentInvalid
        }
        ResourceCredentialErrorKind::RevisionConflict
        | ResourceCredentialErrorKind::CommitFailed
        | ResourceCredentialErrorKind::RandomUnavailable
        | ResourceCredentialErrorKind::StateUnavailable => {
            ResourceManagerSourceIssue::CredentialInvalid
        }
    }
}

fn unknown_index_freshness_needs_reconciliation(
    known: &ResourceManagerResourceInfo,
    refreshed: &ResourceManagerResourceInfo,
) -> bool {
    known.status == ResourceManagerIndexStatus::Indexed
        && known.indexed_at_unix_ms.is_some()
        && known
            .script_facts
            .indexed_folder_modified_at_unix_ms
            .is_none()
        && known
            .script_facts
            .folder_modified_at_unix_ms
            .zip(refreshed.script_facts.folder_modified_at_unix_ms)
            .is_some_and(|(previous, current)| previous != current)
}

fn reconcile_index_freshness(
    known: &ResourceManagerResourceInfo,
    refreshed: &mut ResourceManagerResourceInfo,
) {
    let previous_baseline = known.script_facts.indexed_folder_modified_at_unix_ms;
    refreshed.script_facts.indexed_folder_modified_at_unix_ms = previous_baseline;
    if known.status != ResourceManagerIndexStatus::Indexed
        || known.indexed_at_unix_ms.is_none()
        || previous_baseline.is_some()
    {
        return;
    }
    let Some((previous_observation, current_observation)) = known
        .script_facts
        .folder_modified_at_unix_ms
        .zip(refreshed.script_facts.folder_modified_at_unix_ms)
    else {
        return;
    };
    if previous_observation != current_observation {
        refreshed.status = ResourceManagerIndexStatus::UpdatePending;
        refreshed.update_detected = Some(true);
    }
}

fn restored_index_status(resource: &ResourceManagerResourceInfo) -> ResourceManagerIndexStatus {
    if resource.indexed_at_unix_ms.is_some() {
        ResourceManagerIndexStatus::Indexed
    } else {
        ResourceManagerIndexStatus::Unindexed
    }
}

fn manager_resource_snapshot_matches(
    known: &ResourceManagerResourceInfo,
    refreshed: &ResourceManagerResourceInfo,
) -> bool {
    known.package_name == refreshed.package_name
        && known.absolute_folder_path == refreshed.absolute_folder_path
        && known.credential_absolute_path == refreshed.credential_absolute_path
        && known.credential_file_name == refreshed.credential_file_name
        && known.credential_revision == refreshed.credential_revision
        && known.credential_updated_at_unix_ms == refreshed.credential_updated_at_unix_ms
        && known.credential_modified_at_unix_ms == refreshed.credential_modified_at_unix_ms
        && known.credential_size_bytes == refreshed.credential_size_bytes
        && known.total_size_bytes == refreshed.total_size_bytes
        && known.source_issue.is_none()
        && known.script_facts.boundary_kind == refreshed.script_facts.boundary_kind
        && known.script_facts.primary_entry_ref == refreshed.script_facts.primary_entry_ref
        && known.script_facts.folder_modified_at_unix_ms
            == refreshed.script_facts.folder_modified_at_unix_ms
        && known.script_facts.total_size_bytes == refreshed.script_facts.total_size_bytes
        && known.script_facts.extractor_id == refreshed.script_facts.extractor_id
        && known.script_facts.extractor_version == refreshed.script_facts.extractor_version
        && known.script_facts.completeness == refreshed.script_facts.completeness
        && persistent_index_projection_matches(known, refreshed)
}

fn persistent_index_projection_matches(
    left: &ResourceManagerResourceInfo,
    right: &ResourceManagerResourceInfo,
) -> bool {
    left.llm_semantics == right.llm_semantics
        && left.category == right.category
        && left.keywords == right.keywords
        && left.items == right.items
        && left.stage2_admissions == right.stage2_admissions
        && left.item_count == right.item_count
        && left.item_summary == right.item_summary
        && left.artifact_refs == right.artifact_refs
        && left.orphaned_artifacts == right.orphaned_artifacts
        && left.index_document_revision == right.index_document_revision
        && left.index_stage == right.index_stage
        && left.indexed_at_unix_ms == right.indexed_at_unix_ms
        && index_document_feedback(left) == index_document_feedback(right)
}

fn index_document_feedback(resource: &ResourceManagerResourceInfo) -> Option<&str> {
    resource
        .index_execution
        .last_feedback_code
        .as_deref()
        .filter(|code| {
            matches!(
                *code,
                RESOURCE_INDEX_DOCUMENT_INVALID_FEEDBACK
                    | RESOURCE_INDEX_DOCUMENT_SCHEMA_UNSUPPORTED_FEEDBACK
            )
        })
}

#[derive(Clone, Copy)]
struct CredentialStamp {
    modified_at_unix_ms: Option<u64>,
    size_bytes: u64,
}

fn credential_stamp(path: &Path) -> Result<CredentialStamp, ResourceManagerSourceIssue> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ResourceManagerSourceIssue::CredentialMissing
        } else {
            ResourceManagerSourceIssue::SourceUnreadable
        }
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() == 0 {
        return Err(ResourceManagerSourceIssue::CredentialEmpty);
    }
    Ok(CredentialStamp {
        modified_at_unix_ms: modified_time_from_metadata(&metadata),
        size_bytes: metadata.len(),
    })
}

fn directory_modified_time(path: &Path) -> Result<Option<u64>, ResourceManagerSourceIssue> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ResourceManagerSourceIssue::ContainerMissing
        } else {
            ResourceManagerSourceIssue::SourceUnreadable
        }
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(ResourceManagerSourceIssue::SourceUnreadable);
    }
    Ok(modified_time_from_metadata(&metadata))
}

#[must_use]
pub fn resource_manager_source_is_missing(resource: &ResourceManagerResourceInfo) -> bool {
    match directory_modified_time(Path::new(&resource.absolute_folder_path)) {
        Err(ResourceManagerSourceIssue::ContainerMissing) => return true,
        Err(_) => return false,
        Ok(_) => {}
    }
    matches!(
        credential_stamp(Path::new(&resource.credential_absolute_path)),
        Err(ResourceManagerSourceIssue::CredentialMissing)
    )
}

fn retain_with_source_issue(
    known: &ResourceManagerResourceInfo,
    source_issue: ResourceManagerSourceIssue,
    credential_stamp: Option<CredentialStamp>,
    folder_modified_at_unix_ms: Option<u64>,
    now_unix_ms: u64,
) -> Result<(ResourceManagerResourceInfo, bool), ResourceManagerError> {
    let credential_modified_at_unix_ms =
        credential_stamp.and_then(|stamp| stamp.modified_at_unix_ms);
    let credential_size_bytes = credential_stamp.map(|stamp| stamp.size_bytes);
    let unchanged = known.status == ResourceManagerIndexStatus::Unavailable
        && known.source_issue == Some(source_issue)
        && known.credential_modified_at_unix_ms == credential_modified_at_unix_ms
        && known.credential_size_bytes == credential_size_bytes
        && known.script_facts.folder_modified_at_unix_ms == folder_modified_at_unix_ms;
    if unchanged {
        return Ok((known.clone(), false));
    }
    let mut retained = known.clone();
    retained.record_revision = next_record_revision(known.record_revision)?;
    retained.status = ResourceManagerIndexStatus::Unavailable;
    retained.source_issue = Some(source_issue);
    retained.credential_modified_at_unix_ms = credential_modified_at_unix_ms;
    retained.credential_size_bytes = credential_size_bytes;
    retained.script_facts.folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    retained.script_facts.observed_at_unix_ms = now_unix_ms;
    retained.is_latest = retained
        .script_facts
        .indexed_folder_modified_at_unix_ms
        .zip(folder_modified_at_unix_ms)
        .map(|(indexed, current)| indexed == current);
    retained.update_detected = Some(true);
    retained
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok((retained, true))
}

fn next_record_revision(current: u64) -> Result<u64, ResourceManagerError> {
    current
        .checked_add(1)
        .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))
}

pub(crate) fn directory_root_package(
    resource_id: u64,
    display_name: String,
    now_unix_ms: u64,
) -> ResourceCredentialPackage {
    let credential = ResourceCredential {
        schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        resource_id,
        credential_revision: 1,
        created_at_unix_ms: now_unix_ms,
        updated_at_unix_ms: now_unix_ms,
        display_name,
        boundary_kind: ResourceBoundaryKind::Directory,
        primary_entry: ".".to_owned(),
        manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
        extensions: Default::default(),
    };
    let manifest = ResourceBoundaryManifest {
        schema_id: "yichen.resource_manifest".to_owned(),
        schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        resource_id,
        credential_revision: 1,
        container_relative_root: ".".to_owned(),
        primary_entry: ".".to_owned(),
        entries: vec![ResourceBoundaryEntry {
            relative_ref: ".".to_owned(),
            kind: ResourceBoundaryEntryKind::Directory,
            media_type: None,
            size_bytes: None,
            modified_at_unix_ms: None,
        }],
        include_rules: Vec::new(),
        exclude_rules: Vec::new(),
        associated_files: Vec::new(),
    };
    ResourceCredentialPackage {
        credential,
        manifest,
        extension_metadata: Default::default(),
    }
}

fn manager_credential_template_package() -> ResourceCredentialPackage {
    directory_root_package(
        RESOURCE_CREDENTIAL_TEMPLATE_ID,
        RESOURCE_CREDENTIAL_TEMPLATE_DISPLAY_NAME.to_owned(),
        RESOURCE_CREDENTIAL_TEMPLATE_TIME_UNIX_MS,
    )
}

fn is_exact_manager_credential_template(package: &ResourceCredentialPackage) -> bool {
    let expected = manager_credential_template_package();
    package.credential == expected.credential
        && package.manifest == expected.manifest
        && package.extension_metadata.is_empty()
}

#[allow(clippy::too_many_arguments)]
fn resource_info(
    package: &ResourceCredentialPackage,
    container: &Path,
    credential_path: &Path,
    credential_stamp: Option<CredentialStamp>,
    total_size_bytes: Option<u64>,
    folder_modified_at_unix_ms: Option<u64>,
    observed_at_unix_ms: u64,
    completeness: ResourceManagerFactCompleteness,
) -> Result<ResourceManagerResourceInfo, ResourceManagerError> {
    let absolute_folder_path = absolute_path(container)?;
    let credential_absolute_path = absolute_path(credential_path)?;
    let package_name = package_name_for_directory(container);
    let script_facts = ResourceManagerPackageScriptFacts {
        boundary_kind: package.credential.boundary_kind,
        primary_entry_ref: package.credential.primary_entry.clone(),
        folder_modified_at_unix_ms,
        indexed_folder_modified_at_unix_ms: None,
        total_size_bytes,
        observed_at_unix_ms,
        extractor_id: MANAGER_METADATA_EXTRACTOR_ID.to_owned(),
        extractor_version: MANAGER_METADATA_EXTRACTOR_VERSION.to_owned(),
        completeness,
    };
    let llm_semantics = ResourceManagerPackageLlmSemantics::default();
    let mut resource = ResourceManagerResourceInfo {
        entry_id: entry_id_for_path(&credential_absolute_path),
        resource_id: package.credential.resource_id,
        record_revision: 1,
        package_name,
        absolute_folder_path,
        credential_absolute_path,
        credential_file_name: file_name(credential_path)?,
        credential_revision: package.credential.credential_revision,
        credential_updated_at_unix_ms: package.credential.updated_at_unix_ms,
        credential_modified_at_unix_ms: credential_stamp
            .and_then(|stamp| stamp.modified_at_unix_ms),
        credential_size_bytes: credential_stamp.map(|stamp| stamp.size_bytes),
        status: ResourceManagerIndexStatus::Unindexed,
        source_issue: None,
        index_execution: Default::default(),
        total_size_bytes,
        is_latest: None,
        category: llm_semantics.category,
        keywords: llm_semantics.keywords.clone(),
        item_count: 0,
        item_summary: Vec::new(),
        artifact_refs: Vec::new(),
        orphaned_artifacts: Vec::new(),
        index_document_revision: None,
        index_stage: Default::default(),
        script_facts,
        llm_semantics,
        items: Vec::new(),
        user_metadata_by_item_id: BTreeMap::new(),
        icon_descriptors_by_item_id: BTreeMap::new(),
        information_preview_by_item_id: BTreeMap::new(),
        stage2_admissions: Vec::new(),
        indexed_at_unix_ms: None,
        update_detected: None,
        knowledge_indexed: false,
        information_indexed: false,
    };
    restore_embedded_index_projection(&mut resource, package);
    let presentation = project_manager_item_user_metadata(&resource, package)?;
    resource.user_metadata_by_item_id = presentation.items.clone();
    resource.icon_descriptors_by_item_id =
        project_manager_item_icon_descriptors(&resource, &presentation);
    resource
        .validate()
        .map_err(|_| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))?;
    Ok(resource)
}

pub(crate) fn project_manager_item_icon_descriptors(
    resource: &ResourceManagerResourceInfo,
    presentation: &ResourceManagerUserMetadataProjection,
) -> BTreeMap<String, ResourceManagerItemIconDescriptor> {
    resource
        .items
        .iter()
        .map(|item| {
            let fallback_kind = if matches!(
                item.boundary_kind,
                Some(ResourceBoundaryKind::Directory | ResourceBoundaryKind::Archive)
            ) {
                ResourceManagerIconFallbackKind::Archive
            } else {
                let source_name = item
                    .source_refs
                    .iter()
                    .find(|source| source.role == "resource_boundary")
                    .map(|source| source.relative_ref.as_str())
                    .or_else(|| item.source_labels.first().map(String::as_str));
                icon_fallback_kind_for_source_name(source_name)
            };
            (
                item.item_id.clone(),
                ResourceManagerItemIconDescriptor {
                    fallback_kind,
                    has_custom_icon: resource
                        .user_metadata_by_item_id
                        .get(&item.item_id)
                        .and_then(|metadata| metadata.icon_source_path.as_ref())
                        .is_some(),
                    presentation_revision: presentation.presentation_revision,
                },
            )
        })
        .collect()
}

pub(crate) fn icon_fallback_kind_for_source_name(
    source_name: Option<&str>,
) -> ResourceManagerIconFallbackKind {
    let extension = source_name
        .and_then(|name| Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("mp3" | "flac" | "wav" | "aac" | "m4a" | "ogg" | "opus") => {
            ResourceManagerIconFallbackKind::Music
        }
        Some("mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v") => {
            ResourceManagerIconFallbackKind::Video
        }
        Some("txt" | "md" | "pdf" | "doc" | "docx" | "rtf" | "epub" | "html" | "htm") => {
            ResourceManagerIconFallbackKind::Text
        }
        Some("zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz") => {
            ResourceManagerIconFallbackKind::Archive
        }
        _ => ResourceManagerIconFallbackKind::Unknown,
    }
}

fn restore_embedded_index_projection(
    resource: &mut ResourceManagerResourceInfo,
    package: &ResourceCredentialPackage,
) {
    let Some(declaration) = package
        .credential
        .extensions
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
    else {
        return;
    };
    let Some(bytes) = package
        .extension_metadata
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
    else {
        mark_index_document_invalid(resource);
        return;
    };
    if declaration.metadata_ref != TEMPORARY_INDEX_EXTENSION_REF
        || declaration.schema_ref.as_deref() != Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID)
    {
        mark_index_document_invalid(resource);
        return;
    }
    let document = match decode_resource_index_document(bytes) {
        Ok(document) => document,
        Err(error)
            if error.kind() == ResourceIndexDocumentCodecErrorKind::UnsupportedSchemaVersion =>
        {
            mark_index_document_schema_unsupported(resource);
            return;
        }
        Err(_) => {
            mark_index_document_invalid(resource);
            return;
        }
    };
    if !index_document_matches_credential(&document, package, &resource.package_name)
        || document.artifact_refs.iter().any(|reference| {
            crate::index_artifacts::validate_existing_artifact_extension(package, reference)
                .is_err()
        })
        || document.orphaned_artifacts.iter().any(|orphan| {
            crate::index_artifacts::validate_existing_artifact_extension(package, &orphan.reference)
                .is_err()
        })
    {
        mark_index_document_invalid(resource);
        return;
    }

    let information_completed_item_ids =
        project_resource_information_completion_item_ids(&document, package.credential.resource_id);
    let information_preview_by_item_id =
        project_resource_stage2_information_previews(&document, package.credential.resource_id);
    let stage2_admissions =
        project_resource_stage2_admissions(&document, package.credential.resource_id);
    let database_completed_item_ids = project_resource_database_gate_items(&document, package.credential.resource_id)
        .map(|items| {
            items
                .into_iter()
                .filter(|item| item.database_indexed)
                .map(|item| item.item.item_id)
                .collect::<std::collections::BTreeSet<_>>()
        })
        .unwrap_or_default();
    let mut items = document.items;
    for item in &mut items {
        item.information_indexed = information_completed_item_ids.contains(&item.item_id);
        item.knowledge_indexed = database_completed_item_ids.contains(&item.item_id);
    }

    resource.index_document_revision = Some(document.document_revision);
    resource.stage2_admissions = stage2_admissions;
    resource.llm_semantics = document.package_semantics;
    resource.category = resource.llm_semantics.category;
    resource.keywords = resource.llm_semantics.keywords.clone();
    resource.items = items;
    resource.information_preview_by_item_id = information_preview_by_item_id;
    resource.item_count = resource.items.len() as u64;
    resource.information_indexed =
        !resource.items.is_empty() && resource.items.iter().all(|item| item.information_indexed);
    resource.knowledge_indexed =
        !resource.items.is_empty() && resource.items.iter().all(|item| item.knowledge_indexed);
    resource.item_summary = resource
        .items
        .iter()
        .filter_map(|item| {
            item.llm_semantics
                .name
                .as_ref()
                .map(|name| ResourceManagerItemSummary {
                    item_id: item.item_id.clone(),
                    name: name.clone(),
                    category: item.llm_semantics.category.clone(),
                })
        })
        .take(RESOURCE_MANAGER_MAX_ITEM_SUMMARY)
        .collect();
    resource.artifact_refs = document.artifact_refs;
    resource.orphaned_artifacts = document.orphaned_artifacts;
    resource.index_stage = document.index_stage;
    resource.indexed_at_unix_ms = Some(document.provenance.committed_at_unix_ms);
    resource.status = ResourceManagerIndexStatus::Indexed;
    // A portable credential does not currently carry a comparable live source
    // fingerprint in the manager projection. Freshness therefore remains
    // unknown instead of treating the credential write's directory mtime as a
    // resource update.
    resource.script_facts.indexed_folder_modified_at_unix_ms = None;
    resource.is_latest = None;
    resource.update_detected = None;
}

pub(crate) fn index_document_matches_credential(
    document: &ResourceIndexDocument,
    package: &ResourceCredentialPackage,
    authoritative_package_name: &str,
) -> bool {
    (document.source_snapshot.package_name == authoritative_package_name
        || document.source_snapshot.package_name == package.credential.display_name)
        && document.source_snapshot.credential_revision <= package.credential.credential_revision
        && document.package_script_facts.boundary_kind == package.credential.boundary_kind
        && document.package_script_facts.primary_entry_ref == package.credential.primary_entry
}

fn mark_index_document_invalid(resource: &mut ResourceManagerResourceInfo) {
    resource.status = ResourceManagerIndexStatus::Unindexed;
    resource.index_execution.last_feedback_code =
        Some(RESOURCE_INDEX_DOCUMENT_INVALID_FEEDBACK.to_owned());
}

fn mark_index_document_schema_unsupported(resource: &mut ResourceManagerResourceInfo) {
    // A newer document is not corrupt. Keep the resource visible but outside
    // automatic indexing so this binary cannot overwrite data it cannot read.
    resource.status = ResourceManagerIndexStatus::Unavailable;
    resource.index_execution.last_feedback_code =
        Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_UNSUPPORTED_FEEDBACK.to_owned());
}

fn absolute_path(path: &Path) -> Result<String, ResourceManagerError> {
    if !path.is_absolute() {
        return Err(manager_error(
            ResourceManagerErrorKind::ResultIntegrityFailure,
        ));
    }
    path.to_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))
}

fn entry_id_for_path(absolute_credential_path: &str) -> String {
    let digest = Sha256::digest(absolute_credential_path.as_bytes());
    format!("resource-entry-{digest:x}")
}

fn file_name(path: &Path) -> Result<String, ResourceManagerError> {
    path.file_name()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| manager_error(ResourceManagerErrorKind::ResultIntegrityFailure))
}

pub(crate) fn package_name_for_directory(path: &Path) -> String {
    path.file_name()
        .and_then(|value| value.to_str())
        .map(|value| {
            let mut end = value.len().min(255);
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            &value[..end]
        })
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(RESOURCE_CREDENTIAL_FALLBACK_STEM)
        .to_owned()
}

fn numbered_credential_file_name(resource_id: u64, attempt: u32) -> String {
    if attempt == 1 {
        format!("{resource_id}{RESOURCE_CREDENTIAL_EXTENSION}")
    } else {
        format!("{resource_id}-{attempt}{RESOURCE_CREDENTIAL_EXTENSION}")
    }
}

fn legacy_credential_file_name_for_package(package_name: &str) -> String {
    // The catalog bounds the file label in UTF-8 bytes, which is also no wider
    // than the filesystem's UTF-16 limit for generated names on Windows.
    const MAX_STEM_BYTES: usize =
        WINDOWS_MAX_FILE_NAME_UTF16_UNITS - RESOURCE_CREDENTIAL_EXTENSION.len();

    let mut stem = String::with_capacity(package_name.len());
    for character in package_name.chars() {
        let replacement = if character <= '\u{1f}'
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            ) {
            '_'
        } else {
            character
        };
        if stem.len() + replacement.len_utf8() > MAX_STEM_BYTES {
            break;
        }
        stem.push(replacement);
    }
    let stem = stem.trim_end_matches([' ', '.']);
    let safe_stem = if stem.is_empty() || is_windows_reserved_file_stem(stem) {
        RESOURCE_CREDENTIAL_FALLBACK_STEM
    } else {
        stem
    };
    format!("{safe_stem}{RESOURCE_CREDENTIAL_EXTENSION}")
}

fn is_windows_reserved_file_stem(value: &str) -> bool {
    let device_name = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.']);
    let upper = device_name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{b9}"
                    | "\u{b2}"
                    | "\u{b3}"
            )
        })
}

fn modified_time(path: &Path) -> Option<u64> {
    path.metadata()
        .ok()
        .and_then(|metadata| modified_time_from_metadata(&metadata))
}

fn modified_time_from_metadata(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .filter(|value| *value > 0)
}

fn is_credential_candidate(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("ycr"))
}

pub(crate) const fn manager_error(kind: ResourceManagerErrorKind) -> ResourceManagerError {
    ResourceManagerError { kind }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION, RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID,
        RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION, RESOURCE_INDEX_ARTIFACT_SCHEMA_ID,
        RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        ResourceDatabaseArtifactBinding, ResourceDatabaseIndexSection,
        ResourceDatabaseSourceBinding, ResourceExtensionDeclaration,
        ResourceIndexArtifactAvailability, ResourceIndexArtifactKind, ResourceIndexArtifactOrigin,
        ResourceIndexArtifactOrphan, ResourceIndexArtifactOrphanReason, ResourceIndexArtifactRef,
        ResourceIndexDocumentProvenance, ResourceIndexPipelineCategory,
        ResourceIndexSourceSnapshot, ResourceManagerInvalidCredentialAction,
        ResourceManagerItemLlmSemantics, ResourceManagerItemScriptFacts,
        ResourceManagerResourceItem, ResourceManagerScanRequest, ResourceManagerScanScope,
        ResourceManagerSourceRef, resource_database_index_section_sha256,
    };
    use yichen_files::{ControlledFileRegistry, FileAccessScope};

    use super::*;
    use crate::write_new_package;

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn fixture(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "yichen-resource-manager-{label}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("create fixture");
        root.canonicalize().expect("canonical fixture")
    }

    fn registered_root(
        root: &Path,
    ) -> (
        ControlledFileRegistry,
        FileAccessScope,
        ResourceManagerScanRequest,
    ) {
        let registry = ControlledFileRegistry::default();
        let scope = FileAccessScope::new("person-01".to_owned(), None).expect("scope");
        let reference = registry
            .register_user_selection(scope.clone(), root, 1_000, 100_000)
            .expect("directory reference");
        let request = ResourceManagerScanRequest {
            directory_reference_id: reference.reference_id,
        };
        (registry, scope, request)
    }

    fn discovered_resource(label: &str) -> (PathBuf, ResourceManagerResourceInfo) {
        let root = fixture(label);
        write_new_package(
            &root.join("resource.ycr"),
            &directory_root_package(1, "Resource".to_owned(), 2_000),
        )
        .expect("credential");
        let (registry, scope, request) = registered_root(&root);
        let mut resources = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discovery")
            .resources;
        assert_eq!(resources.len(), 1);
        (root, resources.remove(0))
    }

    #[test]
    fn item_user_metadata_sidecar_preserves_formal_credential_revision() {
        let root = fixture("item-user-metadata");
        let (package, _) = indexed_package();
        write_new_package(&root.join("resource.ycr"), &package).expect("write indexed package");
        let (registry, scope, request) = registered_root(&root);
        let resource = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discover indexed resource")
            .resources
            .into_iter()
            .next()
            .expect("resource");
        let formal_revision = resource.credential_revision;
        let icon = root.join("cover.png");
        fs::write(&icon, b"not-decoded-by-metadata-store").expect("write icon fixture");
        let metadata = ResourceManagerItemUserMetadata {
            display_name: Some("人工标题".to_owned()),
            tags: vec!["收藏".to_owned()],
            icon_source_path: Some(icon.to_string_lossy().into_owned()),
        };
        let (updated, projected, presentation_revision, changed) =
            update_manager_item_user_metadata(
                &resource,
                "resource-item-a",
                formal_revision,
                &metadata,
                4_000,
            )
            .expect("write sidecar");
        assert!(changed);
        assert_eq!(presentation_revision, 1);
        assert_eq!(updated.credential_revision, formal_revision);
        assert_eq!(updated.record_revision, resource.record_revision);
        assert_eq!(projected.get("resource-item-a"), Some(&metadata));
        assert_eq!(
            read_manager_item_user_metadata(&updated)
                .expect("read sidecar")
                .get("resource-item-a"),
            Some(&metadata)
        );

        let (unchanged, _, same_presentation_revision, changed) =
            update_manager_item_user_metadata(
                &updated,
                "resource-item-a",
                formal_revision,
                &metadata,
                5_000,
            )
            .expect("idempotent update");
        assert!(!changed);
        assert_eq!(same_presentation_revision, presentation_revision);
        assert_eq!(unchanged, updated);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn legacy_user_metadata_upgrade_discards_opaque_icon_ref_but_preserves_user_fields() {
        let (mut package, _) = indexed_package();
        let legacy = serde_json::to_vec(&serde_json::json!({
            "schema_id": RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID,
            "schema_version": 1,
            "resource_id": package.credential.resource_id,
            "metadata_revision": 7,
            "items": {
                "resource-item-a": {
                    "display_name": "Pinned title",
                    "tags": ["favorite"],
                    "icon_ref": "opaque-picker-item-123"
                }
            }
        }))
        .expect("legacy metadata payload");
        package.credential.extensions.insert(
            RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE.to_owned(),
            ResourceExtensionDeclaration {
                metadata_ref: RESOURCE_MANAGER_USER_METADATA_EXTENSION_REF.to_owned(),
                schema_ref: Some(RESOURCE_MANAGER_USER_METADATA_SCHEMA_ID.to_owned()),
                size_bytes: legacy.len() as u64,
            },
        );
        package.extension_metadata.insert(
            RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE.to_owned(),
            legacy,
        );

        let projection = decode_manager_user_metadata_extension(&package)
            .expect("decode legacy metadata")
            .expect("legacy metadata exists");
        assert_eq!(projection.metadata_revision, 7);
        let item = projection
            .items
            .get("resource-item-a")
            .expect("item metadata");
        assert_eq!(item.display_name.as_deref(), Some("Pinned title"));
        assert_eq!(item.tags, ["favorite"]);
        assert_eq!(item.icon_source_path, None);
    }

    fn indexed_package() -> (ResourceCredentialPackage, ResourceIndexDocument) {
        let item = ResourceManagerResourceItem {
            item_id: "resource-item-a".to_owned(),
            source_labels: vec![".".to_owned()],
            boundary_kind: Some(yichen_contracts::ResourceBoundaryKind::Directory),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: ".".to_owned(),
                // This general restoration fixture intentionally lacks a
                // provable legacy boundary. The dedicated previous-build
                // fixture below exercises the lossless migration path.
                role: "legacy_unresolved_boundary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 64,
                modified_at_unix_ms: None,
                inspected_at_unix_ms: 2_100,
                detected_formats: vec!["mp3".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics {
                name: Some("Indexed item".to_owned()),
                category: Some("soundtrack".to_owned()),
                keywords: vec!["music".to_owned()],
                ..Default::default()
            },
            knowledge_indexed: false,
            information_indexed: false,
        };
        let semantics = ResourceManagerPackageLlmSemantics {
            category: Some(ResourceIndexPipelineCategory::AudioMusic),
            keywords: vec!["music".to_owned(), "soundtrack".to_owned()],
            short_summary: Some("Recovered from the credential".to_owned()),
            ..Default::default()
        };
        let artifact = ResourceIndexArtifactRef {
            artifact_id: "review-a".to_owned(),
            item_id: None,
            field_id: "package.review".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ExternalSource,
            title: "Review".to_owned(),
            lead: "Lead".to_owned(),
            summary: "Summary".to_owned(),
            source_urls: vec!["https://example.com/review".to_owned()],
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        };
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Indexed Resource".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: None,
                captured_at_unix_ms: 2_100,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: None,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: None,
                observed_at_unix_ms: 2_100,
                extractor_id: MANAGER_METADATA_EXTRACTOR_ID.to_owned(),
                extractor_version: MANAGER_METADATA_EXTRACTOR_VERSION.to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: semantics,
            items: vec![item],
            artifact_refs: vec![artifact],
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "resource-index-run-test".to_owned(),
                pipeline_id: "resource.index_pipeline.test".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["test.script".to_owned()],
                semantic_producers: vec!["test.semantic".to_owned()],
                committed_at_unix_ms: 2_500,
            },
        };
        document.validate().expect("valid current fixture document");
        let mut legacy = serde_json::to_value(&document).expect("serialize fixture document");
        let object = legacy.as_object_mut().expect("document object");
        object.insert(
            "schema_version".to_owned(),
            serde_json::json!(RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION),
        );
        object.remove("index_stage");
        object.remove("orphaned_artifacts");
        let index_bytes = serde_json::to_vec(&legacy).expect("legacy document bytes");
        let decoded =
            decode_resource_index_document(&index_bytes).expect("decode fixture document");

        let mut package = directory_root_package(1, "Indexed Resource".to_owned(), 2_000);
        package.credential.extensions.insert(
            TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
            ResourceExtensionDeclaration {
                metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
                schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                size_bytes: index_bytes.len() as u64,
            },
        );
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
        (package, decoded)
    }

    fn eligible_previous_build_package() -> ResourceCredentialPackage {
        let (mut package, _) = indexed_package();
        let bytes = package
            .extension_metadata
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("legacy index bytes");
        let mut value =
            serde_json::from_slice::<serde_json::Value>(bytes).expect("previous-build index JSON");
        let item = &mut value["items"][0];
        item["boundary_kind"] = serde_json::json!("directory");
        item["source_labels"] = serde_json::json!(["."]);
        item["source_refs"] = serde_json::json!([{"relative_ref": ".", "role": "package_root"}]);
        item["llm_semantics"]["creators"] = serde_json::json!(["Example Author"]);
        *bytes = serde_json::to_vec(&value).expect("eligible previous-build index bytes");
        let size_bytes = bytes.len() as u64;
        package
            .credential
            .extensions
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("legacy index declaration")
            .size_bytes = size_bytes;
        package
    }

    fn indexed_package_with_corrupt_embedded_artifact() -> ResourceCredentialPackage {
        let (mut package, mut document) = indexed_package();
        let candidate = crate::ResourceIndexArtifactCandidate {
            artifact_id: "embedded-review".to_owned(),
            item_id: None,
            field_id: "package.review".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: "Embedded review".to_owned(),
            lead: "Lead".to_owned(),
            summary: "Summary".to_owned(),
            source_urls: Vec::new(),
            body: Some("body".to_owned()),
        };
        let (reference, artifact_bytes) =
            crate::index_artifacts::embedded_artifact(&candidate).expect("embedded artifact");
        document.artifact_refs = vec![reference.clone()];
        document
            .validate()
            .expect("document with embedded artifact");
        let index_bytes = serde_json::to_vec(&document).expect("current index bytes");
        let index_declaration = package
            .credential
            .extensions
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("index declaration");
        index_declaration.size_bytes = index_bytes.len() as u64;
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);

        let namespace = reference
            .extension_namespace
            .as_ref()
            .expect("artifact namespace")
            .clone();
        let extension_ref = reference
            .extension_ref
            .as_ref()
            .expect("artifact extension ref")
            .clone();
        let mut corrupted =
            serde_json::from_slice::<serde_json::Value>(&artifact_bytes).expect("artifact JSON");
        corrupted
            .as_object_mut()
            .expect("artifact object")
            .insert("body".to_owned(), serde_json::json!("evil"));
        let corrupted = serde_json::to_vec(&corrupted).expect("corrupt artifact bytes");
        package.credential.extensions.insert(
            namespace.clone(),
            ResourceExtensionDeclaration {
                metadata_ref: extension_ref,
                schema_ref: Some(RESOURCE_INDEX_ARTIFACT_SCHEMA_ID.to_owned()),
                size_bytes: corrupted.len() as u64,
            },
        );
        package.extension_metadata.insert(namespace, corrupted);
        package
    }

    #[test]
    fn managed_outbox_keeps_one_stable_copy_only_template() {
        let outbox = fixture("managed-template");
        let acquirer = ResourceManagerCredentialAcquirer::new();

        let first_name = acquirer
            .acquire_managed(&outbox)
            .expect("ensure managed template");
        let target = outbox.join(&first_name);
        let first_bytes = fs::read(&target).expect("read first template");
        let second_name = acquirer
            .acquire_managed(&outbox)
            .expect("reuse managed template");
        let second_bytes = fs::read(&target).expect("read reused template");

        assert_eq!(first_name, RESOURCE_CREDENTIAL_TEMPLATE_FILE);
        assert_eq!(second_name, RESOURCE_CREDENTIAL_TEMPLATE_FILE);
        assert_eq!(first_bytes, second_bytes);
        assert!(is_exact_manager_credential_template(
            &read_package(&target).expect("valid blank template")
        ));

        fs::remove_dir_all(outbox).expect("cleanup");
    }

    #[test]
    fn internal_template_regeneration_repairs_corrupt_managed_content() {
        let outbox = fixture("repair-template");
        let acquirer = ResourceManagerCredentialAcquirer::new();
        let file_name = acquirer
            .acquire_managed(&outbox)
            .expect("create managed template");
        let target = outbox.join(file_name);
        fs::write(&target, b"corrupt managed credential").expect("corrupt template");

        acquirer
            .regenerate_managed_template(&outbox)
            .expect("repair managed template");

        assert!(is_exact_manager_credential_template(
            &read_package(&target).expect("repaired template")
        ));
        fs::remove_dir_all(outbox).expect("cleanup");
    }

    #[test]
    fn copied_template_claims_identity_and_folder_name_in_one_rewrite() {
        let root = fixture("claim-template");
        let source = root.join(RESOURCE_CREDENTIAL_TEMPLATE_FILE);
        write_new_package(&source, &manager_credential_template_package()).expect("blank template");
        let (registry, scope, request) = registered_root(&root);
        let mut resources = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discover blank template")
            .resources;
        assert_eq!(resources.len(), 1);
        let template = resources.remove(0);
        assert!(is_manager_credential_template(&template));

        let claimed =
            claim_manager_credential_template(&template, 77, 4_000).expect("claim blank template");
        let folder_name = root
            .file_name()
            .and_then(|value| value.to_str())
            .expect("folder name");

        assert_eq!(claimed.resource_id, 77);
        assert_eq!(claimed.package_name, folder_name);
        assert_eq!(claimed.credential_file_name, "77.ycr");
        assert!(!is_manager_credential_template(&claimed));
        assert!(!source.exists());
        let package =
            read_package(Path::new(&claimed.credential_absolute_path)).expect("claimed package");
        assert_eq!(package.credential.resource_id, 77);
        assert_eq!(package.manifest.resource_id, 77);
        assert_eq!(package.credential.display_name, folder_name);
        assert_eq!(package.credential.created_at_unix_ms, 4_000);

        fs::remove_dir_all(root).expect("cleanup");
    }

    fn assert_issued_credential_imports_from_folder(folder_name: &str) {
        let root = fixture("issued-credential");
        let outbox = root.join("outbox");
        let file_name = ResourceManagerCredentialAcquirer::new()
            .acquire_managed(&outbox)
            .expect("issue the real managed template");
        let issued = outbox.join(&file_name);
        let issued_bytes = fs::read(&issued).expect("read issued template for comparison");
        let folder = root.join(folder_name);
        fs::create_dir(&folder).expect("create a legal long resource folder");
        let copied = folder.join(&file_name);
        fs::copy(&issued, &copied).expect("copy the issued template as the user would");
        let (registry, scope, request) = registered_root(&folder);
        let discovery = ResourceManagerDiscovery::new(&registry);
        let retained = registry
            .retain_readonly_directory_reference(&request.directory_reference_id, &scope, 3_000)
            .expect("retain the same read-only selection as the desktop scan");
        let request = ResourceManagerScanRequest {
            directory_reference_id: retained.reference_id,
        };
        let report = discovery
            .scan(&request, &scope, 3_000)
            .expect("discover copied template");
        assert_eq!(
            report.rejected_credential_count, 0,
            "{:?}", report.import_diagnostics,
        );
        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert!(is_manager_credential_template(resource));
        assert_eq!(Path::new(&resource.absolute_folder_path), folder);

        let claimed = claim_manager_credential_template(resource, 77, 4_000)
            .expect("atomically claim the template and write its final name");
        assert_eq!(claimed.resource_id, 77);
        assert_eq!(claimed.package_name, resource.package_name);
        assert!(folder_name.starts_with(&claimed.package_name));
        assert_eq!(claimed.credential_file_name, "77.ycr");
        assert!(!copied.exists());
        let final_report = discovery
            .scan(&request, &scope, 5_000)
            .expect("read claimed credential");
        assert_eq!(final_report.resources.len(), 1);
        assert_eq!(final_report.resources[0].resource_id, claimed.resource_id);
        assert_eq!(fs::read(&issued).expect("outbox is untouched"), issued_bytes);

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn issued_credential_scans_and_claims_short_ascii_and_chinese_folders() {
        assert_issued_credential_imports_from_folder("Research Pack");
        assert_issued_credential_imports_from_folder("\u{8d44}\u{6599}\u{5305}");
    }

    #[test]
    fn issued_credential_claim_keeps_room_for_the_atomic_backup_name() {
        assert_issued_credential_imports_from_folder(&"a".repeat(245));
    }

    #[cfg(windows)]
    #[test]
    fn issued_credential_discovery_accepts_a_legal_windows_unicode_folder() {
        let folder_name = "\u{754c}".repeat(86);
        assert!(folder_name.len() > 255 && folder_name.encode_utf16().count() < 255);
        assert_issued_credential_imports_from_folder(&folder_name);
    }

    #[test]
    fn issued_credentials_skip_occupied_names_without_rewriting_or_blocking_siblings() {
        let root = fixture("occupied-template-target");
        let outbox = root.join("outbox");
        let issued_name = ResourceManagerCredentialAcquirer::new()
            .acquire_managed(&outbox)
            .expect("issue the real managed template");
        let issued = outbox.join(&issued_name);
        let scan_root = root.join("library");
        let blocked = scan_root.join("A blocked");
        let available = scan_root.join("B available");
        fs::create_dir_all(&blocked).expect("blocked package folder");
        fs::create_dir(&available).expect("available package folder");
        let blocked_copy = blocked.join(&issued_name);
        fs::copy(&issued, &blocked_copy).expect("copy real blank to the blocked folder");
        fs::copy(&issued, available.join(&issued_name)).expect("copy real blank to its sibling");
        let occupied = blocked.join("77.ycr");
        let existing_bytes = b"known bad old credential bytes";
        fs::write(&occupied, existing_bytes).expect("damaged canonical destination");
        let old_journal = crate::legacy_backup_path(&blocked.join("77-2.ycr"))
            .expect("legacy journal path");
        fs::write(&old_journal, b"interrupted old transaction").expect("reserved journal slot");

        let (registry, scope, request) = registered_root(&scan_root);
        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discovery preserves other valid copies");
        assert_eq!(report.credential_candidate_count, 3);
        assert_eq!(report.rejected_credential_count, 1);
        let diagnostics = report.import_diagnostics.expect("import diagnostics");
        assert_eq!(diagnostics.duplicate_credential_count, 0);
        assert_eq!(diagnostics.source_rejections.len(), 1);
        assert_eq!(report.resources.len(), 2);
        for (folder, id, file_name) in [(&blocked, 77, "77-3.ycr"), (&available, 78, "78.ycr")] {
            let template = report.resources.iter().find(|candidate| {
                Path::new(&candidate.absolute_folder_path) == folder
            }).expect("candidate in the chosen folder");
            let claimed = claim_manager_credential_template(template, id, 4_000)
                .expect("claim without overwriting an occupied destination");
            assert_eq!(claimed.resource_id, id);
            assert_eq!(claimed.credential_file_name, file_name);
            assert_eq!(read_package(&folder.join(file_name)).expect("new package").credential.resource_id, id);
        }
        assert_eq!(fs::read(&occupied).expect("no overwrite"), existing_bytes);
        assert_eq!(fs::read(&old_journal).expect("no journal overwrite"), b"interrupted old transaction");
        assert!(!blocked_copy.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn managed_single_file_builder_persists_an_idempotent_discoverable_credential() {
        let root = fixture("single-file-import");
        let folder = root.join("import-book-a1b2c3");
        fs::create_dir(&folder).expect("resource folder");
        let source = folder.join("source.txt");
        fs::write(&source, b"chapter one\nplain text").expect("source text");
        let display_name = folder
            .file_name()
            .and_then(|value| value.to_str())
            .expect("display name")
            .to_owned();
        let package = build_single_file_credential_package(&SingleFileCredentialPackageRequest {
            resource_id: 77,
            display_name,
            primary_entry: "source.txt".to_owned(),
            media_type: "text/plain".to_owned(),
            size_bytes: fs::metadata(&source).expect("source metadata").len(),
            modified_at_unix_ms: Some(2_000),
            now_unix_ms: 3_000,
        })
        .expect("single-file package");
        let acquirer = ResourceManagerCredentialAcquirer::new();
        let credential_name = acquirer
            .persist_single_file_managed(&folder, &package)
            .expect("persist credential");
        assert_eq!(credential_name, "77.ycr");
        assert_eq!(
            acquirer
                .persist_single_file_managed(&folder, &package)
                .expect("idempotent persistence"),
            credential_name
        );
        let legacy = legacy_credential_file_name_for_package(&package.credential.display_name);
        fs::rename(folder.join(&credential_name), folder.join(&legacy)).expect("legacy layout");
        assert_eq!(
            acquirer.persist_single_file_managed(&folder, &package).expect("legacy retry"),
            legacy
        );
        assert!(!folder.join(&credential_name).exists());

        let (registry, scope, request) = registered_root(&root);
        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 4_000)
            .expect("discover managed import");
        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert_eq!(resource.resource_id, 77);
        assert_eq!(
            resource.script_facts.boundary_kind,
            ResourceBoundaryKind::SingleFile
        );
        assert_eq!(resource.script_facts.primary_entry_ref, "source.txt");

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(feature = "temporary-auth-bypass")]
    #[test]
    fn managed_directory_builder_persists_an_idempotent_discoverable_credential() {
        let root = fixture("directory-import");
        let folder = root.join("directory-a1b2c3");
        fs::create_dir(&folder).expect("resource folder");
        fs::create_dir(folder.join("media")).expect("nested folder");
        let text = b"chapter one\nplain text";
        let image = b"not-a-real-png-but-stable";
        fs::write(folder.join("chapter.txt"), text).expect("source text");
        fs::write(folder.join("media").join("cover.png"), image).expect("source image");
        let entries = vec![
            ManagedDirectoryCredentialEntry {
                relative_ref: "chapter.txt".to_owned(),
                media_type: Some("text/plain".to_owned()),
                size_bytes: text.len() as u64,
                sha256: format!("{:x}", sha2::Sha256::digest(text)),
                modified_at_unix_ms: None,
            },
            ManagedDirectoryCredentialEntry {
                relative_ref: "media/cover.png".to_owned(),
                media_type: Some("image/png".to_owned()),
                size_bytes: image.len() as u64,
                sha256: format!("{:x}", sha2::Sha256::digest(image)),
                modified_at_unix_ms: None,
            },
        ];
        let package = build_directory_credential_package(&DirectoryCredentialPackageRequest {
            resource_id: 78,
            display_name: "directory-a1b2c3".to_owned(),
            entries,
            now_unix_ms: 3_000,
        })
        .expect("directory package");
        let acquirer = ResourceManagerCredentialAcquirer::new();
        let credential_name = acquirer
            .persist_directory_managed(&folder, &package)
            .expect("persist credential");
        assert_eq!(credential_name, "78.ycr");
        assert_eq!(
            acquirer
                .persist_directory_managed(&folder, &package)
                .expect("idempotent persistence"),
            credential_name
        );

        let (registry, scope, request) = registered_root(&root);
        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 4_000)
            .expect("discover managed directory");
        assert_eq!(report.resources.len(), 1);
        assert_eq!(report.resources[0].resource_id, 78);
        assert_eq!(
            report.resources[0].script_facts.boundary_kind,
            ResourceBoundaryKind::Directory
        );
        assert_eq!(report.resources[0].script_facts.primary_entry_ref, ".");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[cfg(feature = "temporary-auth-bypass")]
    #[test]
    fn managed_directory_persistence_rejects_an_unexpected_file() {
        let root = fixture("directory-import-extra");
        let folder = root.join("directory-a1b2c3");
        fs::create_dir(&folder).expect("resource folder");
        let text = b"chapter one";
        fs::write(folder.join("chapter.txt"), text).expect("source text");
        fs::write(folder.join("unexpected.bin"), b"extra").expect("unexpected source");
        let package = build_directory_credential_package(&DirectoryCredentialPackageRequest {
            resource_id: 79,
            display_name: "directory-a1b2c3".to_owned(),
            entries: vec![ManagedDirectoryCredentialEntry {
                relative_ref: "chapter.txt".to_owned(),
                media_type: Some("text/plain".to_owned()),
                size_bytes: text.len() as u64,
                sha256: format!("{:x}", sha2::Sha256::digest(text)),
                modified_at_unix_ms: None,
            }],
            now_unix_ms: 3_000,
        })
        .expect("directory package");
        let error = ResourceManagerCredentialAcquirer::new()
            .persist_directory_managed(&folder, &package)
            .expect_err("unexpected source must be rejected");
        assert_eq!(error.kind(), ResourceManagerErrorKind::InvalidRequest);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn reserved_template_identity_is_rejected_without_the_exact_blank_shape() {
        let root = fixture("forged-template");
        write_new_package(
            &root.join("forged.ycr"),
            &directory_root_package(
                RESOURCE_CREDENTIAL_TEMPLATE_ID,
                "not the managed template".to_owned(),
                2_000,
            ),
        )
        .expect("write structurally valid reserved credential");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan forged template");

        assert!(report.resources.is_empty());
        assert_eq!(report.rejected_credential_count, 1);
        assert_eq!(report.import_diagnostics.as_ref().expect("diagnostics").source_rejections, vec![
            ResourceManagerCredentialRejection { issue: ResourceManagerSourceIssue::CredentialContentInvalid, count: 1 },
        ]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_reports_bounded_rejection_reasons_without_accepting_damaged_credentials() {
        use std::io::Write;
        use yichen_contracts::RESOURCE_CREDENTIAL_FILE;
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

        let root = fixture("discovery-rejection-reasons");
        let package = directory_root_package(20, "Accepted".to_owned(), 2_000);
        write_new_package(&root.join("valid.ycr"), &package).expect("valid credential");
        fs::write(root.join("empty-a.ycr"), []).expect("empty credential");
        fs::write(root.join("empty-b.ycr"), []).expect("second empty credential");
        fs::write(root.join("broken.ycr"), b"not a ZIP archive").expect("broken credential");
        fs::File::create(root.join("oversized.ycr")).expect("oversized fixture")
            .set_len(crate::MAX_PACKAGE_BYTES + 1).expect("size limit fixture");
        let raw_package = |name: &str, mutate: fn(&mut serde_json::Value)| {
            let mut files = package_files(&package).expect("accepted package metadata");
            let mut credential: serde_json::Value = serde_json::from_slice(
                files.get(RESOURCE_CREDENTIAL_FILE).expect("credential metadata"),
            ).expect("credential JSON");
            mutate(&mut credential);
            files.insert(RESOURCE_CREDENTIAL_FILE.to_owned(), serde_json::to_vec(&credential).expect("mutated JSON"));
            let mut writer = ZipWriter::new(fs::File::create(root.join(name)).expect("new raw fixture"));
            let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for (file_name, bytes) in files {
                writer.start_file(file_name, options).expect("raw archive member");
                writer.write_all(&bytes).expect("raw metadata");
            }
            writer.finish().expect("raw archive");
        };
        raw_package("checksum.ycr", |credential| { credential["display_name"] = serde_json::json!("Tampered"); });
        raw_package("future.ycr", |credential| {
            credential["schema_version"] = serde_json::json!(RESOURCE_CREDENTIAL_SCHEMA_VERSION + 1);
        });
        let (registry, scope, request) = registered_root(&root);
        let report = ResourceManagerDiscovery::new(&registry).scan(&request, &scope, 3_000).expect("bounded discovery");
        let diagnostics = report.import_diagnostics.as_ref().expect("typed import facts");
        assert_eq!(report.resources.len(), 1);
        assert_eq!(report.rejected_credential_count, 6);
        assert_eq!(diagnostics.candidate_credential_count, 7);
        assert_eq!(diagnostics.accepted_credential_count, 1);
        for (issue, count) in [
            (ResourceManagerSourceIssue::CredentialEmpty, 2),
            (ResourceManagerSourceIssue::CredentialArchiveInvalid, 1),
            (ResourceManagerSourceIssue::CredentialChecksumMismatch, 1),
            (ResourceManagerSourceIssue::CredentialVersionUnsupported, 1),
            (ResourceManagerSourceIssue::CredentialArchiveTooLarge, 1),
        ] {
            assert_eq!(diagnostics.source_rejections.iter().find(|rejection| rejection.issue == issue)
                .map(|rejection| rejection.count), Some(count));
        }
        assert_eq!(diagnostics.source_rejections.len(), 5);
        report.validate().expect("counts and bounded reason invariants");
        let diagnostic_json = serde_json::to_string(diagnostics).expect("safe diagnostics");
        assert!(!diagnostic_json.contains(".ycr") && !diagnostic_json.contains(&root.to_string_lossy().to_string()));
        assert_eq!(fs::read(root.join("broken.ycr")).expect("retained invalid input"), b"not a ZIP archive");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_zero_candidates_reports_zero_accepted_without_changing_scan_permissions() {
        let root = fixture("discovery-zero-candidates");
        fs::write(root.join("notes.txt"), b"not a credential candidate").expect("ordinary body");
        let (registry, scope, request) = registered_root(&root);
        let report = ResourceManagerDiscovery::new(&registry).scan(&request, &scope, 3_000).expect("empty discovery");
        assert_eq!(report.import_diagnostics, Some(ResourceManagerImportDiagnostics::default()));
        assert!(report.resources.is_empty());
        assert!(report.scanned_directory_count > 0);
        let unauthorized = FileAccessScope::new("person-other".to_owned(), None).expect("other owner");
        assert!(ResourceManagerDiscovery::new(&registry).scan(&request, &unauthorized, 3_000).is_err());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_accepts_arbitrary_ycr_names_without_reading_resource_bodies() {
        let root = fixture("discovery");
        let alpha = root.join("alpha");
        fs::create_dir_all(&alpha).expect("alpha");
        let body = alpha.join("opaque.video");
        fs::write(&body, vec![0xA5; 8_192]).expect("body");
        let credential = alpha.join("My custom credential.YCR");
        write_new_package(
            &credential,
            &directory_root_package(20, "A: Study".to_owned(), 2_000),
        )
        .expect("credential");
        fs::write(alpha.join("not-a-credential.txt"), b"ignored").expect("ignored");
        fs::write(root.join("broken.ycr"), b"not a credential").expect("broken");

        #[cfg(windows)]
        let _locked_body = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .share_mode(0)
                .open(&body)
                .expect("lock resource body")
        };

        let (registry, scope, request) = registered_root(&root);
        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan");
        assert_eq!(report.credential_candidate_count, 2);
        assert_eq!(report.rejected_credential_count, 1);
        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert_eq!(resource.package_name, "alpha");
        assert_eq!(resource.credential_file_name, "My custom credential.YCR");
        assert!(Path::new(&resource.absolute_folder_path).is_absolute());
        assert!(Path::new(&resource.credential_absolute_path).is_absolute());
        assert!(resource.total_size_bytes.unwrap_or_default() >= 8_192);
        assert!(resource.items.is_empty());
        assert_eq!(
            resource.llm_semantics,
            ResourceManagerPackageLlmSemantics::default()
        );
        assert_eq!(report.changed_resource_count, 1);
        #[cfg(windows)]
        drop(_locked_body);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_restores_the_complete_embedded_index_projection() {
        let root = fixture("restore-index");
        let credential = root.join("indexed.ycr");
        let (package, document) = indexed_package();
        write_new_package(&credential, &package).expect("indexed credential");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan indexed credential");

        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert_eq!(resource.status, ResourceManagerIndexStatus::Indexed);
        assert_eq!(resource.llm_semantics, document.package_semantics);
        assert_eq!(resource.category, document.package_semantics.category);
        assert_eq!(resource.keywords, document.package_semantics.keywords);
        let mut expected_items = document.items.clone();
        expected_items[0].information_indexed = true;
        assert_eq!(resource.items, expected_items);
        assert!(resource.information_indexed);
        assert_eq!(resource.item_count, 1);
        assert_eq!(resource.item_summary.len(), 1);
        assert_eq!(resource.item_summary[0].name, "Indexed item");
        assert_eq!(resource.artifact_refs, document.artifact_refs);
        assert_eq!(
            resource.index_document_revision,
            Some(document.document_revision)
        );
        assert_eq!(resource.index_stage, document.index_stage);
        assert_eq!(resource.indexed_at_unix_ms, Some(2_500));
        assert_eq!(
            resource.script_facts.indexed_folder_modified_at_unix_ms,
            None
        );
        assert_eq!(resource.is_latest, None);
        assert_eq!(resource.update_detected, None);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_projects_information_and_database_completion_independently() {
        let root = fixture("restore-information-and-database-index");
        let credential = root.join("indexed.ycr");
        let (mut package, mut document) = indexed_package();
        document.items[0].source_labels = vec!["source.txt".to_owned()];
        document.items[0].boundary_kind = Some(ResourceBoundaryKind::SingleFile);
        document.items[0].source_refs = vec![ResourceManagerSourceRef {
            relative_ref: "source.txt".to_owned(),
            role: "candidate_source".to_owned(),
        }];
        let item = &document.items[0];
        let mut database_section = ResourceDatabaseIndexSection {
            schema_id: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
            publication_revision: 1,
            source: ResourceDatabaseSourceBinding {
                item_id: item.item_id.clone(),
                item_projection_sha256:
                    crate::database_index_authority::resource_database_item_projection_sha256(item)
                        .expect("database item projection"),
                source_relative_ref: item.source_refs[0].relative_ref.clone(),
                source_sha256: "b".repeat(64),
            },
            resource_copy: ResourceDatabaseArtifactBinding {
                relative_ref: "易辰数据/资源副本/item.md".to_owned(),
                sha256: "c".repeat(64),
                size_bytes: 4,
            },
            database: ResourceDatabaseArtifactBinding {
                relative_ref: "易辰数据/数据库/item.json".to_owned(),
                sha256: "d".repeat(64),
                size_bytes: 8,
            },
            database_schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
            classification_id: "plain_text".to_owned(),
            entry_count: 1,
            indexed_at_unix_ms: 2_600,
            section_sha256: String::new(),
        };
        database_section.section_sha256 = resource_database_index_section_sha256(&database_section)
            .expect("database section digest");
        document
            .published_sections
            .push(serde_json::to_value(database_section).expect("database section JSON"));
        assert!(
            crate::database_index_authority::project_resource_database_gate_items(&document, package.credential.resource_id)
                .expect("combined database projection")[0]
                .database_indexed
        );
        let index_bytes = crate::encode_resource_index_document(&document)
            .expect("encode combined index document");
        package
            .credential
            .extensions
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("index declaration")
            .size_bytes = index_bytes.len() as u64;
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
        write_new_package(&credential, &package).expect("combined credential");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan combined credential");

        let resource = report.resources.first().expect("combined resource");
        assert!(resource.information_indexed);
        assert!(resource.knowledge_indexed);
        assert!(resource.items[0].information_indexed);
        assert!(resource.items[0].knowledge_indexed);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_projects_missing_item_artifacts_as_first_class_orphans() {
        let root = fixture("restore-orphaned-artifact");
        let credential = root.join("indexed.ycr");
        let (mut package, mut document) = indexed_package();
        let orphan = ResourceIndexArtifactOrphan {
            reference: ResourceIndexArtifactRef {
                artifact_id: "missing-item-review".to_owned(),
                item_id: Some("item-missing".to_owned()),
                field_id: "item.review".to_owned(),
                kind: ResourceIndexArtifactKind::LongFormText,
                origin: ResourceIndexArtifactOrigin::ModelGenerated,
                title: "Missing item review".to_owned(),
                lead: "The item is absent but its review remains.".to_owned(),
                summary: "Retained metadata.".to_owned(),
                source_urls: Vec::new(),
                sha256: None,
                body_bytes: None,
                extension_namespace: None,
                extension_ref: None,
                availability: ResourceIndexArtifactAvailability::SourceOnly,
            },
            reason: ResourceIndexArtifactOrphanReason::ItemMissing,
            orphaned_at_document_revision: 2,
        };
        document.orphaned_artifacts = vec![orphan.clone()];
        let index_bytes = crate::encode_resource_index_document(&document)
            .expect("encode current orphan document");
        package
            .credential
            .extensions
            .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
            .expect("index declaration")
            .size_bytes = index_bytes.len() as u64;
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
        write_new_package(&credential, &package).expect("indexed credential");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan indexed credential");

        assert_eq!(report.resources.len(), 1);
        assert_eq!(report.resources[0].orphaned_artifacts, vec![orphan]);
        assert!(
            report.resources[0]
                .artifact_refs
                .iter()
                .all(|reference| reference.artifact_id != "missing-item-review")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_corrupt_index_extension_is_isolated_to_one_visible_resource() {
        let root = fixture("invalid-index");
        let credential = root.join("invalid-index.ycr");
        let index_bytes = br#"{"schema_version":2}"#.to_vec();
        let mut package = directory_root_package(1, "Invalid Index".to_owned(), 2_000);
        package.credential.extensions.insert(
            TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
            ResourceExtensionDeclaration {
                metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
                schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                size_bytes: index_bytes.len() as u64,
            },
        );
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
        write_new_package(&credential, &package).expect("credential with corrupt index");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan credential with corrupt index");

        assert_eq!(report.rejected_credential_count, 0);
        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert_eq!(resource.status, ResourceManagerIndexStatus::Unindexed);
        assert_eq!(
            resource.index_execution.last_feedback_code.as_deref(),
            Some(RESOURCE_INDEX_DOCUMENT_INVALID_FEEDBACK)
        );
        assert!(resource.items.is_empty());
        assert!(resource.artifact_refs.is_empty());
        assert_eq!(resource.index_stage, Default::default());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_future_index_schema_is_preserved_and_skipped_instead_of_reported_corrupt() {
        let root = fixture("future-index");
        let credential = root.join("future-index.ycr");
        let index_bytes = br#"{"schema_version":3}"#.to_vec();
        let mut package = directory_root_package(1, "Future Index".to_owned(), 2_000);
        package.credential.extensions.insert(
            TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
            ResourceExtensionDeclaration {
                metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
                schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                size_bytes: index_bytes.len() as u64,
            },
        );
        package
            .extension_metadata
            .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes);
        write_new_package(&credential, &package).expect("credential with future index");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan credential with future index");

        assert_eq!(report.rejected_credential_count, 0);
        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert_eq!(resource.status, ResourceManagerIndexStatus::Unavailable);
        assert_eq!(resource.source_issue, None);
        assert_eq!(
            resource.index_execution.last_feedback_code.as_deref(),
            Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_UNSUPPORTED_FEEDBACK)
        );
        assert!(resource.items.is_empty());
        assert!(resource.artifact_refs.is_empty());
        assert_eq!(resource.index_stage, Default::default());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_corrupt_embedded_artifact_invalidates_only_its_index_projection() {
        let root = fixture("invalid-index-artifact");
        let credential = root.join("invalid-artifact.ycr");
        write_new_package(
            &credential,
            &indexed_package_with_corrupt_embedded_artifact(),
        )
        .expect("credential with corrupt embedded artifact");
        let (registry, scope, request) = registered_root(&root);

        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan credential with corrupt artifact");

        assert_eq!(report.rejected_credential_count, 0);
        assert_eq!(report.resources.len(), 1);
        let resource = &report.resources[0];
        assert_eq!(resource.status, ResourceManagerIndexStatus::Unindexed);
        assert_eq!(
            resource.index_execution.last_feedback_code.as_deref(),
            Some(RESOURCE_INDEX_DOCUMENT_INVALID_FEEDBACK)
        );
        assert!(resource.items.is_empty());
        assert!(resource.artifact_refs.is_empty());
        assert_eq!(resource.index_stage, Default::default());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn duplicate_numeric_ids_do_not_collapse_location_entries() {
        let root = fixture("duplicate-ids");
        for name in ["alpha", "beta"] {
            let directory = root.join(name);
            fs::create_dir_all(&directory).expect("resource directory");
            write_new_package(
                &directory.join(format!("{name}.ycr")),
                &directory_root_package(9, name.to_owned(), 2_000),
            )
            .expect("credential");
        }
        let (registry, scope, request) = registered_root(&root);
        let report = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("scan");
        assert_eq!(report.resources.len(), 2);
        assert_eq!(report.resources[0].resource_id, 9);
        assert_eq!(report.resources[1].resource_id, 9);
        assert_ne!(report.resources[0].entry_id, report.resources[1].entry_id);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn indexing_normalizes_embedded_display_name_without_renaming_the_credential() {
        let (root, resource) = discovered_resource("normalize-name");
        let folder_name = root
            .file_name()
            .and_then(|value| value.to_str())
            .expect("folder name")
            .to_owned();
        let normalized =
            normalize_manager_credential_for_index(&resource, 4_000).expect("normalize credential");
        assert_eq!(normalized.resource_id, resource.resource_id);
        assert_eq!(normalized.record_revision, resource.record_revision);
        assert_eq!(normalized.package_name, folder_name);
        assert_eq!(normalized.credential_file_name, resource.credential_file_name);
        assert_eq!(normalized.credential_absolute_path, resource.credential_absolute_path);
        assert_eq!(normalized.credential_revision, 2);
        let package = read_package(Path::new(&normalized.credential_absolute_path))
            .expect("normalized package");
        assert_eq!(package.credential.resource_id, resource.resource_id);
        assert_eq!(package.credential.display_name, normalized.package_name);
        assert_eq!(package.credential.credential_revision, 2);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn normalization_rebinds_and_preserves_the_complete_embedded_index() {
        let root = fixture("normalize-indexed");
        let credential = root.join("resource.ycr");
        let (package, _) = indexed_package();
        write_new_package(&credential, &package).expect("indexed credential");
        let (registry, scope, request) = registered_root(&root);
        let mut resources = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discover indexed credential")
            .resources;
        let resource = resources.remove(0);
        let expected_items = resource.items.clone();
        let expected_artifacts = resource.artifact_refs.clone();
        let folder_name = root
            .file_name()
            .and_then(|value| value.to_str())
            .expect("folder name")
            .to_owned();

        let normalized =
            normalize_manager_credential_for_index(&resource, 4_000).expect("normalize indexed");
        assert_eq!(normalized.status, ResourceManagerIndexStatus::Indexed);
        assert_eq!(normalized.items, expected_items);
        assert_eq!(normalized.artifact_refs, expected_artifacts);
        assert_eq!(normalized.package_name, folder_name);
        assert_eq!(normalized.credential_revision, 2);

        let package = read_package(Path::new(&normalized.credential_absolute_path))
            .expect("normalized package");
        let document = decode_resource_index_document(
            package
                .extension_metadata
                .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
                .expect("index bytes"),
        )
        .expect("normalized index");
        assert_eq!(
            document.source_snapshot.package_name,
            normalized.package_name
        );
        assert_eq!(document.source_snapshot.credential_revision, 2);
        assert_eq!(normalized.index_stage, document.index_stage);
        document.validate().expect("valid rebound document");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn duplicate_identity_reassignment_updates_the_archive_not_only_the_catalog() {
        let (root, resource) = discovered_resource("reassign-id");
        let reassigned =
            reassign_manager_resource_identity(&resource, 77, 4_000).expect("reassign credential");
        assert_eq!(reassigned.resource_id, 77);
        assert_eq!(reassigned.record_revision, 2);
        let package = read_package(Path::new(&reassigned.credential_absolute_path))
            .expect("reassigned package");
        assert_eq!(package.credential.resource_id, 77);
        assert_eq!(package.manifest.resource_id, 77);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn identity_reassignment_rejects_a_stale_catalog_stamp_before_reading() {
        let (root, resource) = discovered_resource("reassign-stale-source");
        fs::write(
            &resource.credential_absolute_path,
            b"changed after discovery",
        )
        .expect("change credential bytes");

        let error = reassign_manager_resource_identity(&resource, 77, 4_000)
            .expect_err("stale catalog must not authorize an identity rewrite");

        assert_eq!(
            error.kind(),
            ResourceManagerErrorKind::CredentialSourceChanged
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn identity_reassignment_respects_the_credential_file_lock() {
        let (root, resource) = discovered_resource("reassign-locked-source");
        let path = Path::new(&resource.credential_absolute_path);
        let lock = CredentialFileLock::acquire(path).expect("hold credential lock");

        let error = reassign_manager_resource_identity(&resource, 77, 4_000)
            .expect_err("concurrent credential writer must be rejected");

        assert_eq!(
            error.kind(),
            ResourceManagerErrorKind::CredentialWriteFailed
        );
        drop(lock);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn duplicate_identity_reassignment_preserves_and_rebases_the_embedded_index() {
        let root = fixture("reassign-indexed");
        let credential = root.join("indexed.ycr");
        let (package, _) = indexed_package();
        write_new_package(&credential, &package).expect("indexed credential");
        let (registry, scope, request) = registered_root(&root);
        let mut resources = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discover indexed credential")
            .resources;
        let resource = normalize_manager_credential_for_index(&resources.remove(0), 3_500)
            .expect("advance indexed credential before reassignment");
        assert_eq!(resource.credential_revision, 2);
        let expected_semantics = resource.llm_semantics.clone();
        let expected_items = resource.items.clone();
        let expected_artifacts = resource.artifact_refs.clone();

        let reassigned =
            reassign_manager_resource_identity(&resource, 77, 4_000).expect("reassign indexed");
        assert_eq!(reassigned.resource_id, 77);
        assert_eq!(reassigned.status, ResourceManagerIndexStatus::Indexed);
        assert_eq!(reassigned.llm_semantics, expected_semantics);
        assert_eq!(reassigned.items, expected_items);
        assert_eq!(reassigned.artifact_refs, expected_artifacts);
        assert_eq!(reassigned.credential_revision, 1);

        let package = read_package(Path::new(&reassigned.credential_absolute_path))
            .expect("reassigned package");
        let document = decode_resource_index_document(
            package
                .extension_metadata
                .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
                .expect("index bytes"),
        )
        .expect("reassigned index");
        assert_eq!(document.source_snapshot.credential_revision, 1);
        assert_eq!(reassigned.index_stage, document.index_stage);
        document.validate().expect("valid rebased document");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn known_refresh_uses_exact_paths_and_compares_the_embedded_projection() {
        let root = fixture("known-refresh");
        let alpha = root.join("alpha");
        let beta = root.join("beta");
        fs::create_dir_all(&alpha).expect("alpha");
        fs::create_dir_all(&beta).expect("beta");
        let alpha_credential = alpha.join("alpha.ycr");
        write_new_package(
            &alpha_credential,
            &directory_root_package(1, "Alpha".to_owned(), 2_000),
        )
        .expect("alpha credential");
        let (registry, scope, request) = registered_root(&root);
        let discovered = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discovery");

        let mut reads = 0_u64;
        let unchanged = refresh_known_resources_with_reader(
            &discovered.resources,
            4_000,
            |known, path, now| {
                reads = reads.saturating_add(1);
                read_refreshed_resource(known, path, now)
            },
        )
        .expect("unchanged");
        assert_eq!(reads, 0);
        assert_eq!(unchanged.changed_resource_count, 0);
        assert_eq!(unchanged.unchanged_resource_count, 1);
        assert_eq!(unchanged.resources, discovered.resources);

        let mut stale_folder = discovered.resources.clone();
        stale_folder[0].script_facts.folder_modified_at_unix_ms = Some(1);
        let mut folder_triggered_reads = 0_u64;
        let folder_changed =
            refresh_known_resources_with_reader(&stale_folder, 4_500, |known, path, now| {
                folder_triggered_reads = folder_triggered_reads.saturating_add(1);
                read_refreshed_resource(known, path, now)
            })
            .expect("folder mtime change");
        assert_eq!(folder_triggered_reads, 0);
        assert_eq!(folder_changed.changed_resource_count, 1);
        assert_eq!(folder_changed.resources[0].resource_id, 1);

        replace_package(
            &alpha_credential,
            &directory_root_package(99, "Replacement".to_owned(), 5_000),
        )
        .expect("replace registered credential with another identity");
        let mut stale_identity = folder_changed.resources;
        stale_identity[0].credential_modified_at_unix_ms = Some(1);
        stale_identity[0].credential_size_bytes = Some(1);
        let conflicted = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(&stale_identity, 5_500)
            .expect("identity conflict is retained as a source issue");
        assert_eq!(conflicted.resources[0].resource_id, 1);
        assert_eq!(
            conflicted.resources[0].source_issue,
            Some(ResourceManagerSourceIssue::CredentialContentInvalid)
        );
        assert_eq!(
            conflicted.resources[0].status,
            ResourceManagerIndexStatus::Unavailable
        );

        write_new_package(
            &beta.join("new-neighbor.ycr"),
            &directory_root_package(2, "Beta".to_owned(), 4_000),
        )
        .expect("new neighbor");
        let still_known = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(&discovered.resources, 5_000)
            .expect("refresh exact paths");
        assert_eq!(still_known.resources.len(), 1);

        let mut stale = still_known.resources;
        stale[0].credential_modified_at_unix_ms = Some(1);
        stale[0].credential_size_bytes = Some(1);
        let changed = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(&stale, 6_000)
            .expect("changed credential");
        assert_eq!(changed.changed_resource_count, 1);
        assert_ne!(changed.resources[0].credential_size_bytes, Some(1));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn refresh_rehydrates_old_catalog_projection_without_losing_stage_or_artifacts() {
        let root = fixture("refresh-index-projection");
        let credential = root.join("indexed.ycr");
        let (package, expected_document) = indexed_package();
        write_new_package(&credential, &package).expect("indexed credential");
        let (registry, scope, request) = registered_root(&root);
        let discovery = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("initial discovery");
        let indexed = discovery.resources[0].clone();

        let stable_unknown = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(std::slice::from_ref(&indexed), 4_000)
            .expect("preserve unknown freshness without a fingerprint scan");
        assert_eq!(stable_unknown.changed_resource_count, 0);
        assert_eq!(stable_unknown.unchanged_resource_count, 1);
        assert_eq!(
            stable_unknown.resources[0]
                .script_facts
                .indexed_folder_modified_at_unix_ms,
            None
        );
        assert_eq!(stable_unknown.resources[0].is_latest, None);
        assert_eq!(stable_unknown.resources[0].update_detected, None);
        let unchanged = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(&stable_unknown.resources, 4_500)
            .expect("refresh unknown freshness");
        assert_eq!(unchanged.changed_resource_count, 0);
        assert_eq!(unchanged.unchanged_resource_count, 1);
        assert_eq!(unchanged.resources, stable_unknown.resources);

        let mut old_catalog = indexed;
        old_catalog.record_revision = 9;
        old_catalog.status = ResourceManagerIndexStatus::Unindexed;
        old_catalog.index_execution = Default::default();
        old_catalog.llm_semantics = Default::default();
        old_catalog.category = None;
        old_catalog.keywords.clear();
        old_catalog.items.clear();
        old_catalog.icon_descriptors_by_item_id.clear();
        old_catalog.stage2_admissions.clear();
        old_catalog.item_count = 0;
        old_catalog.item_summary.clear();
        old_catalog.information_indexed = false;
        old_catalog.knowledge_indexed = false;
        old_catalog.artifact_refs.clear();
        old_catalog.index_stage = Default::default();
        old_catalog.indexed_at_unix_ms = None;
        old_catalog.script_facts.indexed_folder_modified_at_unix_ms = None;
        old_catalog.is_latest = None;
        old_catalog.update_detected = None;
        old_catalog
            .validate()
            .expect("valid old catalog projection");

        let refreshed = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(std::slice::from_ref(&old_catalog), 5_000)
            .expect("rehydrate old catalog");
        let resource = &refreshed.resources[0];
        assert_eq!(refreshed.changed_resource_count, 1);
        assert_eq!(resource.record_revision, 10);
        assert_eq!(resource.status, ResourceManagerIndexStatus::Indexed);
        assert_eq!(resource.llm_semantics, expected_document.package_semantics);
        let mut expected_items = expected_document.items.clone();
        expected_items[0].information_indexed = true;
        assert_eq!(resource.items, expected_items);
        assert!(resource.information_indexed);
        assert_eq!(resource.artifact_refs, expected_document.artifact_refs);
        assert_eq!(resource.index_stage, expected_document.index_stage);
        assert_eq!(resource.indexed_at_unix_ms, Some(2_500));
        assert_eq!(resource.is_latest, None);
        assert_eq!(resource.update_detected, None);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn discovery_is_read_only_and_explicit_admission_retains_legacy_upgrade() {
        let root = fixture("previous-build-stage2-admission");
        let credential = root.join("previous-build.ycr");
        write_new_package(&credential, &eligible_previous_build_package())
            .expect("previous-build credential");
        let before = fs::read(&credential).expect("credential before discovery");
        let (registry, scope, request) = registered_root(&root);

        let discovery = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("read-only discovery");
        let imported = &discovery.resources[0];
        assert_eq!(imported.credential_revision, 1);
        assert_eq!(
            fs::read(&credential).expect("credential after discovery"),
            before
        );

        let read_only_refresh = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(std::slice::from_ref(imported), 3_250)
            .expect("read-only refresh");
        assert_eq!(
            fs::read(&credential).expect("credential after refresh"),
            before
        );
        let imported = &read_only_refresh.resources[0];

        let admission = crate::credential_authority::reconcile_credential_index_authority(
            &credential,
            imported.resource_id,
            3_500,
        )
        .expect("explicit admission performs the compatibility migration");
        assert!(matches!(
            admission.migration,
            crate::credential_authority::CredentialIndexMigrationOutcome::UpgradedLegacyDirect { .. }
        ));

        let refreshed = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(std::slice::from_ref(imported), 4_000)
            .expect("refresh reads the explicitly migrated credential");
        assert_eq!(refreshed.changed_resource_count, 1);
        assert_eq!(refreshed.resources[0].credential_revision, 2);
        assert_eq!(
            refreshed.resources[0].stage2_admissions,
            [yichen_contracts::ResourceManagerStage2ItemAdmission::new(
                "resource-item-a".to_owned(),
                yichen_contracts::ResourceManagerStage2AdmissionStatus::Eligible,
            )]
        );

        let package = read_package(&credential).expect("upgraded credential");
        let document = crate::temporary_index_commit::read_existing_index_document(&package)
            .expect("read embedded index")
            .expect("embedded index");
        assert!(document.index_stage.fact_snapshot.is_none());
        assert!(
            crate::project_stage1_direct_published_roster(&document, 1)
                .expect("published roster")
                .is_some()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn restored_index_detects_change_before_its_freshness_baseline_is_established() {
        let root = fixture("restore-index-early-change");
        let credential = root.join("indexed.ycr");
        let (package, _) = indexed_package();
        write_new_package(&credential, &package).expect("indexed credential");
        let (registry, scope, request) = registered_root(&root);
        let discovery = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("initial discovery");
        let mut indexed = discovery.resources[0].clone();
        let observed = indexed
            .script_facts
            .folder_modified_at_unix_ms
            .expect("filesystem observation");
        indexed.script_facts.folder_modified_at_unix_ms = Some(observed.saturating_sub(1).max(1));
        indexed.script_facts.indexed_folder_modified_at_unix_ms = None;
        indexed.is_latest = None;
        indexed.update_detected = None;
        indexed.validate().expect("valid prior observation");

        let refreshed = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(std::slice::from_ref(&indexed), 4_000)
            .expect("detect early change");
        let resource = &refreshed.resources[0];

        assert_eq!(resource.status, ResourceManagerIndexStatus::UpdatePending);
        assert_eq!(
            resource.script_facts.indexed_folder_modified_at_unix_ms,
            None
        );
        assert_eq!(resource.is_latest, None);
        assert_eq!(resource.update_detected, Some(true));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn waiting_refresh_preserves_the_complete_catalog_record_when_source_facts_change() {
        let (root, mut known) = discovered_resource("waiting-active-refresh");
        known.status = ResourceManagerIndexStatus::WaitingForChannel;
        known.record_revision = 9;
        known.credential_modified_at_unix_ms = Some(1);
        known.credential_size_bytes = Some(1);
        known.script_facts.folder_modified_at_unix_ms = Some(1);
        known.index_execution.attempt_count = 2;
        known.index_execution.next_retry_at_unix_ms = Some(9_000);
        known.index_execution.last_feedback_code = Some("resource.index.retryable".to_owned());
        let expected = known.clone();

        let report =
            refresh_known_resources_with_reader(std::slice::from_ref(&known), 8_000, |_, _, _| {
                panic!("an active resource must not be read")
            })
            .expect("active refresh");

        assert_eq!(report.changed_resource_count, 0);
        assert_eq!(report.unchanged_resource_count, 1);
        assert_eq!(report.resources, vec![expected]);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn running_refresh_preserves_the_complete_catalog_record_when_source_facts_change() {
        let (root, discovered) = discovered_resource("running-active-refresh");

        for status in [
            ResourceManagerIndexStatus::Indexing,
            ResourceManagerIndexStatus::Updating,
        ] {
            let mut known = discovered.clone();
            known.status = status;
            known.record_revision = 12;
            known.credential_modified_at_unix_ms = Some(1);
            known.credential_size_bytes = Some(1);
            known.script_facts.folder_modified_at_unix_ms = Some(1);
            known.index_execution.attempt_count = 1;
            known.index_execution.last_feedback_code = Some("resource.index.running".to_owned());
            let expected = known.clone();

            let report = refresh_known_resources_with_reader(
                std::slice::from_ref(&known),
                8_000,
                |_, _, _| panic!("a running resource must not be read"),
            )
            .expect("running refresh");

            assert_eq!(report.changed_resource_count, 0);
            assert_eq!(report.unchanged_resource_count, 1);
            assert_eq!(report.resources, vec![expected]);
        }
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn non_active_refresh_removes_a_catalog_only_index_missing_from_ycr() {
        let (root, mut known) = discovered_resource("non-active-refresh");
        known.status = ResourceManagerIndexStatus::Indexed;
        known.indexed_at_unix_ms = Some(4_000);
        known.script_facts.indexed_folder_modified_at_unix_ms =
            known.script_facts.folder_modified_at_unix_ms;
        known.is_latest = Some(true);
        known.credential_modified_at_unix_ms = Some(1);
        known.credential_size_bytes = Some(1);
        let previous_revision = known.record_revision;

        let report = refresh_known_resources(std::slice::from_ref(&known), 8_000)
            .expect("non-active refresh");
        let refreshed = &report.resources[0];

        assert_eq!(report.changed_resource_count, 1);
        assert_eq!(report.unchanged_resource_count, 0);
        assert_eq!(refreshed.record_revision, previous_revision + 1);
        assert_eq!(refreshed.status, ResourceManagerIndexStatus::Unindexed);
        assert_eq!(refreshed.indexed_at_unix_ms, None);
        assert_ne!(refreshed.credential_size_bytes, Some(1));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn missing_known_credential_evicts_location_and_explicit_scan_rediscovers_it() {
        let root = fixture("missing");
        let credential = root.join("custom.ycr");
        write_new_package(
            &credential,
            &directory_root_package(1, "Missing".to_owned(), 2_000),
        )
        .expect("credential");
        let (registry, scope, request) = registered_root(&root);
        let discovered = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 3_000)
            .expect("discovery");
        fs::remove_file(&credential).expect("remove credential");
        let unavailable = ResourceManagerDiscovery::new(&registry)
            .refresh_known_catalog(&discovered.resources, 4_000)
            .expect("unavailable");
        assert_eq!(unavailable.changed_resource_count, 0);
        assert_eq!(unavailable.unchanged_resource_count, 0);
        assert_eq!(unavailable.scan_issue_count, 1);
        assert!(unavailable.resources.is_empty());
        write_new_package(
            &credential,
            &directory_root_package(1, "Missing".to_owned(), 2_000),
        )
        .expect("restore credential");
        let restored = ResourceManagerDiscovery::new(&registry)
            .scan(&request, &scope, 7_000)
            .expect("explicit scan rediscovers credential");
        assert_eq!(restored.resources.len(), 1);
        assert_eq!(restored.resources[0].source_issue, None);
        assert_eq!(
            restored.resources[0].status,
            ResourceManagerIndexStatus::Unindexed
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn missing_container_and_invalid_credential_are_not_conflated() {
        let (container_root, known) = discovered_resource("missing-container");
        fs::remove_dir_all(&container_root).expect("remove container");
        let missing = refresh_known_resources(std::slice::from_ref(&known), 4_000)
            .expect("missing container");
        assert!(missing.resources.is_empty());
        assert_eq!(missing.changed_resource_count, 0);
        assert_eq!(missing.scan_issue_count, 1);

        let (invalid_root, invalid_known) = discovered_resource("invalid-credential");
        fs::write(&invalid_known.credential_absolute_path, b"not a credential")
            .expect("damage credential");
        let invalid = refresh_known_resources(std::slice::from_ref(&invalid_known), 5_000)
            .expect("invalid credential");
        assert_eq!(
            invalid.resources[0].source_issue,
            Some(ResourceManagerSourceIssue::CredentialArchiveInvalid)
        );
        assert!(!resource_manager_source_is_missing(&invalid.resources[0]));
        fs::remove_dir_all(invalid_root).expect("cleanup invalid container");
    }

    #[test]
    fn invalid_credential_delete_intent_freezes_restart_but_allows_explicit_apply() {
        let (root, known) = discovered_resource("intent-delete");
        fs::write(&known.credential_absolute_path, b"not a credential").expect("damage credential");
        let invalid = refresh_known_resources(std::slice::from_ref(&known), 4_000)
            .expect("refresh invalid credential")
            .resources
            .remove(0);
        let sibling = root.join("retain.txt");
        fs::write(&sibling, b"retain").expect("sibling");
        let scope = ResourceManagerScanScope {
            scan_scope_id: "scope-intent-delete".to_owned(),
            root_display_name: "Resources".to_owned(),
            activated_at_unix_ms: 1_000,
            generation: 1,
        };
        let intent = crate::build_invalid_credential_resolution_intent(
            &invalid,
            &scope,
            ResourceManagerInvalidCredentialAction::Delete,
            "delete-token".to_owned(),
            5_000,
        )
        .expect("build delete intent");

        let source_before_restart = fs::read(&invalid.credential_absolute_path).expect("source");
        let prepared_file_state = crate::inspect_invalid_credential_resolution_file(&intent)
            .expect("prepared-before-filesystem");
        assert_eq!(
            prepared_file_state,
            crate::ResourceManagerInvalidCredentialFileReconcileResult::ReplayFile
        );
        assert_eq!(
            prepared_file_state.disposition(),
            yichen_contracts::ResourceManagerInvalidCredentialReconcileDisposition::FreezeFailed,
            "an unchanged file after restart must require an explicit new user action"
        );
        assert_eq!(
            fs::read(&invalid.credential_absolute_path).expect("unchanged source"),
            source_before_restart,
            "restart inspection must not perform the destructive action"
        );
        let applied =
            crate::apply_invalid_credential_resolution_file(&intent).expect("apply delete intent");
        assert!(matches!(
            applied,
            crate::ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
                replacement_resource: None,
                applied_file_stamp: None
            }
        ));
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent)
                .expect("filesystem-before-finalize"),
            applied
        );
        assert_eq!(
            crate::apply_invalid_credential_resolution_file(&intent)
                .expect("repeat applied delete"),
            applied
        );
        assert_eq!(fs::read(&sibling).expect("sibling retained"), b"retain");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn invalid_credential_replace_intent_recovers_internal_backup_and_detects_tampering() {
        assert_eq!(
            crate::RESOURCE_INVALID_CREDENTIAL_RESOLUTION_CONFLICT_CODE,
            "resource.invalid_credential_resolution_conflict"
        );
        assert_eq!(
            crate::RESOURCE_INVALID_CREDENTIAL_RESOLUTION_FROZEN_FAILED_CODE,
            "resource.invalid_credential_resolution_frozen_failed"
        );
        let (root, known) = discovered_resource("intent-replace");
        fs::write(&known.credential_absolute_path, b"not a credential").expect("damage credential");
        let invalid = refresh_known_resources(std::slice::from_ref(&known), 4_000)
            .expect("refresh invalid credential")
            .resources
            .remove(0);
        let scope = ResourceManagerScanScope {
            scan_scope_id: "scope-intent-replace".to_owned(),
            root_display_name: "Resources".to_owned(),
            activated_at_unix_ms: 1_000,
            generation: 1,
        };
        let intent = crate::build_invalid_credential_resolution_intent(
            &invalid,
            &scope,
            ResourceManagerInvalidCredentialAction::ReplaceEmpty,
            "replace-token".to_owned(),
            5_000,
        )
        .expect("build replace intent");
        let target = PathBuf::from(&invalid.credential_absolute_path);
        let backup = crate::backup_path(&target).expect("backup path");

        fs::rename(&target, &backup).expect("simulate crash after old-file rename");
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent)
                .expect("partial filesystem commit"),
            crate::ResourceManagerInvalidCredentialFileReconcileResult::ReplayFile
        );
        let applied = crate::apply_invalid_credential_resolution_file(&intent)
            .expect("recover and apply replacement");
        let (
            crate::ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
                replacement_resource: Some(replacement),
                applied_file_stamp: Some(applied_stamp),
            },
            crate::ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
                replacement_resource: Some(replayed_replacement),
                applied_file_stamp: Some(replayed_stamp),
            },
        ) = (
            applied,
            crate::inspect_invalid_credential_resolution_file(&intent)
                .expect("filesystem-before-finalize"),
        )
        else {
            panic!("exact replacement must be ready for database finalization");
        };
        assert_eq!(replacement, replayed_replacement);
        assert_eq!(applied_stamp, replayed_stamp);
        assert_eq!(replacement.entry_id, invalid.entry_id);
        assert_eq!(replacement.record_revision, invalid.record_revision + 1);
        assert!(!backup.exists());

        fs::write(&target, b"tampered after replacement").expect("tamper replacement");
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent)
                .expect("tamper classification"),
            crate::ResourceManagerInvalidCredentialFileReconcileResult::Conflict
        );
        assert_eq!(
            crate::apply_invalid_credential_resolution_file(&intent)
                .expect_err("ambiguous third state must not be overwritten")
                .kind(),
            ResourceManagerErrorKind::CredentialSourceChanged
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn invalid_credential_legacy_journal_proves_only_the_exact_installed_replacement() {
        let (root, known) = discovered_resource("intent-legacy-journal");
        let target = PathBuf::from(&known.credential_absolute_path);
        let damaged = b"frozen damaged credential bytes";
        fs::write(&target, damaged).expect("damage only the fixture");
        let modified = fs::metadata(&target).unwrap().modified().unwrap();
        let invalid = refresh_known_resources(&[known], 4_000).unwrap().resources.remove(0);
        let scope = ResourceManagerScanScope {
            scan_scope_id: "scope-intent-legacy-journal".to_owned(),
            root_display_name: "Resources".to_owned(),
            activated_at_unix_ms: 1_000,
            generation: 1,
        };
        let build = || {
            crate::build_invalid_credential_resolution_intent(
                &invalid,
                &scope,
                ResourceManagerInvalidCredentialAction::ReplaceEmpty,
                "legacy-journal-token".to_owned(),
                5_000,
            )
        };
        let intent = build().unwrap();
        let legacy = crate::legacy_backup_path(&target).unwrap();
        let current = crate::backup_path(&target).unwrap();
        fs::rename(&target, &legacy).unwrap();
        let foreign = b"unrelated file created after the original journal";
        fs::write(&target, foreign).unwrap();
        assert_eq!(
            build().unwrap_err().kind(),
            ResourceManagerErrorKind::CredentialSourceChanged
        );
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent).unwrap(),
            crate::ResourceManagerInvalidCredentialFileReconcileResult::Conflict
        );
        assert_eq!(
            crate::apply_invalid_credential_resolution_file(&intent)
                .unwrap_err()
                .kind(),
            ResourceManagerErrorKind::CredentialSourceChanged
        );
        assert_eq!(fs::read(&target).unwrap(), foreign);
        assert_eq!(fs::read(&legacy).unwrap(), damaged);

        fs::remove_file(&target).unwrap();
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent)
                .unwrap()
                .disposition(),
            yichen_contracts::ResourceManagerInvalidCredentialReconcileDisposition::FreezeFailed
        );
        assert!(!target.exists());
        let mut applied = crate::apply_invalid_credential_resolution_file(&intent).unwrap();
        let installed = fs::read(&target).unwrap();
        assert_ne!(installed, damaged);
        assert!(!legacy.exists());

        fs::write(&legacy, damaged).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&legacy)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let crate::ResourceManagerInvalidCredentialFileReconcileResult::FinalizeDb {
            replacement_resource: Some(replacement),
            ..
        } = &mut applied else {
            panic!("explicit retry must prove installation");
        };
        // Simulating an interrupted unlink changes only the directory observation.
        replacement.script_facts.folder_modified_at_unix_ms =
            directory_modified_time(&root).unwrap();
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent).unwrap(),
            applied,
            "a read-only restart may finalize the DB after the exact file was installed"
        );
        assert_eq!(crate::apply_invalid_credential_resolution_file(&intent).unwrap(), applied);
        assert_eq!(
            fs::read(&legacy).unwrap(),
            damaged,
            "a proof read leaves the old bytes intact"
        );
        assert_eq!(fs::read(&target).unwrap(), installed);
        fs::write(&current, b"another backup").unwrap();
        assert_eq!(
            crate::inspect_invalid_credential_resolution_file(&intent).unwrap(),
            crate::ResourceManagerInvalidCredentialFileReconcileResult::Conflict
        );
        assert_eq!(fs::read(&target).unwrap(), installed);
        assert_eq!(fs::read(&legacy).unwrap(), damaged);
        assert_eq!(fs::read(&current).unwrap(), b"another backup");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn historical_managed_credential_names_are_available_for_idempotent_retries() {
        assert_eq!(
            legacy_credential_file_name_for_package("Research Pack"),
            "Research Pack.ycr"
        );
        assert_eq!(
            legacy_credential_file_name_for_package("A: Study?"),
            "A_ Study_.ycr"
        );
        assert_eq!(legacy_credential_file_name_for_package("CON"), "resource.ycr");
        assert_eq!(
            legacy_credential_file_name_for_package("lpt9.notes"),
            "resource.ycr"
        );
        assert_eq!(
            legacy_credential_file_name_for_package("COM\u{b9}"),
            "resource.ycr"
        );
        assert_eq!(legacy_credential_file_name_for_package("..."), "resource.ycr");
        let long_name = "界".repeat(300);
        let generated = legacy_credential_file_name_for_package(&long_name);
        assert!(generated.encode_utf16().count() <= WINDOWS_MAX_FILE_NAME_UTF16_UNITS);
        assert!(generated.ends_with(RESOURCE_CREDENTIAL_EXTENSION));
        assert_eq!(package_name_for_directory(Path::new("/")), "resource");
    }
}
