//! Credential-authoritative, package-local database index storage.
//!
//! Completion is claimed only by a valid typed YCR section. The package-local
//! JSON keeps every entry required to rebuild an optional central query cache.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID, RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
    RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID, RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
    ResourceDatabaseArtifactBinding, ResourceDatabaseDocument, ResourceDatabaseIndexSection,
    ResourceDatabaseSourceBinding, ResourceIndexDocument, ResourceManagerResourceItem,
    XingshiKnowledgeMaterialEntryInput, resource_database_index_section_sha256,
};

use crate::temporary_index_commit::{
    ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
};
use crate::{CredentialFileLock, read_package, recover_backup, replace_package};

pub const RESOURCE_DATABASE_MANAGED_ROOT: &str = "易辰数据";
pub const RESOURCE_DATABASE_COPY_DIRECTORY: &str = "易辰数据/资源副本";
pub const RESOURCE_DATABASE_DIRECTORY: &str = "易辰数据/数据库";
const ARTIFACT_MAX_BYTES: usize = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceDatabaseAuthorityErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    CredentialMismatch,
    IndexDocumentInvalid,
    FormalItemMissing,
    FormalItemChanged,
    SectionInvalid,
    CompletionConflict,
    CommitAdmissionDenied,
    ManagedPathInvalid,
    ArtifactUnavailable,
    ArtifactDigestMismatch,
    DatabaseDocumentInvalid,
    WriteFailed,
    Overflow,
}

pub struct ResourceDatabaseAuthorityError {
    kind: ResourceDatabaseAuthorityErrorKind,
}

impl ResourceDatabaseAuthorityError {
    #[must_use]
    pub const fn kind(&self) -> ResourceDatabaseAuthorityErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ResourceDatabaseAuthorityErrorKind::InvalidRequest => {
                "resource.database_index.invalid_request"
            }
            ResourceDatabaseAuthorityErrorKind::CredentialUnavailable => {
                "resource.database_index.credential_unavailable"
            }
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch => {
                "resource.database_index.credential_mismatch"
            }
            ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid => {
                "resource.database_index.document_invalid"
            }
            ResourceDatabaseAuthorityErrorKind::FormalItemMissing => {
                "resource.database_index.formal_item_missing"
            }
            ResourceDatabaseAuthorityErrorKind::FormalItemChanged => {
                "resource.database_index.formal_item_changed"
            }
            ResourceDatabaseAuthorityErrorKind::SectionInvalid => {
                "resource.database_index.section_invalid"
            }
            ResourceDatabaseAuthorityErrorKind::CompletionConflict => {
                "resource.database_index.completion_conflict"
            }
            ResourceDatabaseAuthorityErrorKind::CommitAdmissionDenied => {
                "resource.database_index.commit_admission_denied"
            }
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid => {
                "resource.database_index.managed_path_invalid"
            }
            ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable => {
                "resource.database_index.artifact_unavailable"
            }
            ResourceDatabaseAuthorityErrorKind::ArtifactDigestMismatch => {
                "resource.database_index.artifact_digest_mismatch"
            }
            ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid => {
                "resource.database_index.database_document_invalid"
            }
            ResourceDatabaseAuthorityErrorKind::WriteFailed => {
                "resource.database_index.write_failed"
            }
            ResourceDatabaseAuthorityErrorKind::Overflow => "resource.database_index.overflow",
        }
    }
}

impl fmt::Debug for ResourceDatabaseAuthorityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceDatabaseAuthorityError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceDatabaseAuthorityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ResourceDatabaseAuthorityError {}

#[derive(Clone, Debug, PartialEq)]
pub enum ResourceDatabaseCompletionInspection {
    NotCompleted {
        current_source: ResourceDatabaseSourceBinding,
    },
    Completed {
        section: ResourceDatabaseIndexSection,
    },
    Invalid {
        kind: ResourceDatabaseAuthorityErrorKind,
        current_source: Option<ResourceDatabaseSourceBinding>,
        section: Option<ResourceDatabaseIndexSection>,
        /// Canonical raw-section fence when the typed section itself is
        /// corrupt. An explicit reindex may supply this as its expected prior
        /// digest to replace exactly those bytes.
        previous_section_sha256: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceDatabaseRelativePaths {
    pub resource_copy_relative_ref: String,
    pub database_relative_ref: String,
}

pub struct ResourceDatabaseCommitRequest<'a> {
    pub credential_path: &'a Path,
    pub resource_id: u64,
    pub expected_source: &'a ResourceDatabaseSourceBinding,
    pub classification_id: &'a str,
    pub ingest_id: &'a str,
    pub resource_copy_bytes: &'a [u8],
    pub entries: &'a [XingshiKnowledgeMaterialEntryInput],
    pub indexed_at_unix_ms: u64,
    /// `None` admits only a first publication. Reindex freezes the exact old
    /// section digest so two workers cannot replace each other.
    pub expected_previous_section_sha256: Option<&'a str>,
}

pub struct ResourceDatabasePublishRequest<'a> {
    pub credential_path: &'a Path,
    pub resource_id: u64,
    pub expected_source: &'a ResourceDatabaseSourceBinding,
    pub ingest_id: &'a str,
    pub resource_copy: ResourceDatabaseArtifactBinding,
    pub database: ResourceDatabaseArtifactBinding,
    pub classification_id: &'a str,
    pub entry_count: u64,
    pub indexed_at_unix_ms: u64,
    pub expected_previous_section_sha256: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceDatabaseCommitResult {
    pub section: ResourceDatabaseIndexSection,
    pub database_document: ResourceDatabaseDocument,
    pub credential_revision: u64,
    pub wrote_credential: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceDatabasePublishedDocument {
    pub section: ResourceDatabaseIndexSection,
    pub document: ResourceDatabaseDocument,
    pub credential_revision: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResourceDatabaseGateItem {
    pub item: ResourceManagerResourceItem,
    pub database_indexed: bool,
}

/// Returns the only supported artifact locations. Runtime preparation and the
/// final commit share this function so neither side duplicates path policy.
pub fn database_index_relative_paths(
    item_id: &str,
    source_sha256: &str,
    ingest_id: &str,
) -> Result<ResourceDatabaseRelativePaths, ResourceDatabaseAuthorityError> {
    if item_id.trim().is_empty()
        || !is_sha256(source_sha256)
        || ingest_id.trim().is_empty()
        || ingest_id.len() > 256
        || ingest_id.chars().any(char::is_control)
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let item_key = &sha256_bytes(item_id.as_bytes())[..20];
    let ingest_key = &sha256_bytes(ingest_id.as_bytes())[..20];
    let source_key = &source_sha256[..20];
    Ok(ResourceDatabaseRelativePaths {
        resource_copy_relative_ref: format!(
            "{RESOURCE_DATABASE_COPY_DIRECTORY}/item-{item_key}-{source_key}-{ingest_key}.md"
        ),
        database_relative_ref: format!(
            "{RESOURCE_DATABASE_DIRECTORY}/item-{item_key}-{source_key}-{ingest_key}.json"
        ),
    })
}

/// Canonical digest of the structure-owned item fields. LLM semantics,
/// database completion booleans, and document revision are deliberately not
/// part of this fence.
pub fn resource_database_item_projection_sha256(
    item: &ResourceManagerResourceItem,
) -> Result<String, ResourceDatabaseAuthorityError> {
    #[derive(Serialize)]
    struct Projection<'a> {
        schema_id: &'static str,
        schema_version: u16,
        item_id: &'a str,
        boundary_kind: &'a Option<yichen_contracts::ResourceBoundaryKind>,
        containing_group: &'a Option<String>,
        source_refs: &'a [yichen_contracts::ResourceManagerSourceRef],
        script_facts: &'a yichen_contracts::ResourceManagerItemScriptFacts,
    }
    item.validate()
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    let bytes = serde_json::to_vec(&Projection {
        schema_id: "yichen.resource.database_item_projection",
        schema_version: 1,
        item_id: &item.item_id,
        boundary_kind: &item.boundary_kind,
        containing_group: &item.containing_group,
        source_refs: &item.source_refs,
        script_facts: &item.script_facts,
    })
    .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    Ok(sha256_bytes(&bytes))
}

/// Credential-authoritative completion read. No application database is
/// consulted. Artifact absence or digest mismatch is reported precisely.
pub fn inspect_resource_database_completion(
    credential_path: &Path,
    resource_id: u64,
    item_id: &str,
    source_relative_ref: &str,
) -> Result<ResourceDatabaseCompletionInspection, ResourceDatabaseAuthorityError> {
    validate_read_request(credential_path, resource_id, item_id, source_relative_ref)?;
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let document = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::FormalItemMissing))?;
    let root = package_root(credential_path)?;
    let current_source = resolve_current_source(
        &root,
        resource_id,
        formal_item(&document.items, item_id)?,
        source_relative_ref,
    )?;
    let section = match database_section_for_item(&document.published_sections, item_id) {
        Ok(section) => section,
        Err(kind) => {
            return Ok(ResourceDatabaseCompletionInspection::Invalid {
                kind,
                current_source: Some(current_source),
                section: None,
                previous_section_sha256: raw_database_section_fence(
                    &document.published_sections,
                    item_id,
                ),
            });
        }
    };
    let Some(section) = section else {
        return Ok(ResourceDatabaseCompletionInspection::NotCompleted { current_source });
    };
    if section.source != current_source {
        return Ok(ResourceDatabaseCompletionInspection::Invalid {
            kind: ResourceDatabaseAuthorityErrorKind::FormalItemChanged,
            current_source: Some(current_source),
            previous_section_sha256: Some(section.section_sha256.clone()),
            section: Some(section),
        });
    }
    if let Err(kind) = verify_section_artifacts(&root, &section) {
        return Ok(ResourceDatabaseCompletionInspection::Invalid {
            kind,
            current_source: Some(current_source),
            previous_section_sha256: Some(section.section_sha256.clone()),
            section: Some(section),
        });
    }
    Ok(ResourceDatabaseCompletionInspection::Completed { section })
}

/// Resolves the current formal item/source fence without consulting or parsing
/// any existing database-index section. Reindex uses this to repair a corrupt
/// or stale prior publication without inheriting its source claim.
pub fn resolve_current_resource_database_source(
    credential_path: &Path,
    resource_id: u64,
    item_id: &str,
    source_relative_ref: &str,
) -> Result<ResourceDatabaseSourceBinding, ResourceDatabaseAuthorityError> {
    validate_read_request(credential_path, resource_id, item_id, source_relative_ref)?;
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let document = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::FormalItemMissing))?;
    resolve_current_source(
        &package_root(credential_path)?,
        resource_id,
        formal_item(&document.items, item_id)?,
        source_relative_ref,
    )
}

/// Writes content-addressed candidates first, then performs one YCR replace.
/// A failed YCR write may leave unreferenced files but can never claim success.
pub fn commit_resource_database_index(
    request: ResourceDatabaseCommitRequest<'_>,
) -> Result<ResourceDatabaseCommitResult, ResourceDatabaseAuthorityError> {
    commit_resource_database_index_with_admission(request, || Some(()))
}

/// Prepare immutable artifacts outside the session fence. The desktop owner
/// holds its current identity lease only across the credential replacement.
pub fn commit_resource_database_index_with_admission<G>(
    request: ResourceDatabaseCommitRequest<'_>,
    enter: impl FnOnce() -> Option<G>,
) -> Result<ResourceDatabaseCommitResult, ResourceDatabaseAuthorityError> {
    validate_commit_request(&request)?;
    let _lock = lock_and_recover(request.credential_path)?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != request.resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let existing = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::FormalItemMissing))?;
    let root = package_root(request.credential_path)?;
    let current_source = resolve_current_source(
        &root,
        request.resource_id,
        formal_item(&existing.items, &request.expected_source.item_id)?,
        &request.expected_source.source_relative_ref,
    )?;
    if current_source != *request.expected_source {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::FormalItemChanged,
        ));
    }
    let (previous, repairing_invalid) = match database_section_for_item(
        &existing.published_sections,
        &request.expected_source.item_id,
    ) {
        Ok(previous) => (previous, false),
        Err(ResourceDatabaseAuthorityErrorKind::SectionInvalid)
            if raw_database_section_fence(
                &existing.published_sections,
                &request.expected_source.item_id,
            )
            .as_deref()
                == request.expected_previous_section_sha256 =>
        {
            (None, true)
        }
        Err(kind) => return Err(authority_error(kind)),
    };
    let unfenced_existing =
        previous.is_some() && request.expected_previous_section_sha256.is_none();
    match (&previous, request.expected_previous_section_sha256) {
        (None, None) => {}
        (None, Some(_)) if repairing_invalid => {}
        (Some(section), Some(expected)) if section.section_sha256 == expected => {}
        (Some(_), None) => {}
        _ => {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::CompletionConflict,
            ));
        }
    }

    let database_document = ResourceDatabaseDocument {
        schema_id: RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
        source: current_source.clone(),
        classification_id: request.classification_id.to_owned(),
        indexed_at_unix_ms: request.indexed_at_unix_ms,
        entries: request.entries.to_vec(),
    };
    database_document.validate().map_err(|_| {
        authority_error(ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid)
    })?;
    let database_bytes = serde_json::to_vec(&database_document).map_err(|_| {
        authority_error(ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid)
    })?;
    if database_bytes.len() > ARTIFACT_MAX_BYTES {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid,
        ));
    }
    let paths = database_index_relative_paths(
        &request.expected_source.item_id,
        &request.expected_source.source_sha256,
        request.ingest_id,
    )?;
    let copy_binding = artifact_binding(
        &paths.resource_copy_relative_ref,
        request.resource_copy_bytes,
    )?;
    let database_binding = artifact_binding(&paths.database_relative_ref, &database_bytes)?;
    let publication_revision = match previous.as_ref() {
        Some(section) => section
            .publication_revision
            .checked_add(1)
            .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::Overflow))?,
        None => 1,
    };
    let mut section = ResourceDatabaseIndexSection {
        schema_id: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
        publication_revision,
        source: current_source,
        resource_copy: copy_binding,
        database: database_binding,
        database_schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
        classification_id: request.classification_id.to_owned(),
        entry_count: request.entries.len() as u64,
        indexed_at_unix_ms: request.indexed_at_unix_ms,
        section_sha256: String::new(),
    };
    section.section_sha256 = resource_database_index_section_sha256(&section)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
    section
        .validate()
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;

    if previous.as_ref().is_some_and(|old| {
        old.source == section.source
            && old.resource_copy.sha256 == section.resource_copy.sha256
            && old.database.sha256 == section.database.sha256
            && old.classification_id == section.classification_id
    }) {
        let old = previous.expect("checked previous database section");
        let database_document = read_database_document_at(&root, &old)?;
        return Ok(ResourceDatabaseCommitResult {
            section: old,
            database_document,
            credential_revision: package.credential.credential_revision,
            wrote_credential: false,
        });
    }
    if unfenced_existing {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CompletionConflict,
        ));
    }

    write_managed_file(
        &root,
        &paths.resource_copy_relative_ref,
        request.resource_copy_bytes,
    )?;
    write_managed_file(&root, &paths.database_relative_ref, &database_bytes)?;
    if sha256_file(&resolve_portable_file(
        &root,
        &section.source.source_relative_ref,
    )?)? != section.source.source_sha256
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::FormalItemChanged,
        ));
    }

    let next_credential_revision = package
        .credential
        .credential_revision
        .checked_add(1)
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::Overflow))?;
    package.credential.credential_revision = next_credential_revision;
    package.credential.updated_at_unix_ms = request.indexed_at_unix_ms;
    package.manifest.credential_revision = next_credential_revision;
    let package_name = existing.source_snapshot.package_name.clone();
    let mut next = crate::index_document::rebind_resource_index_document_source(
        &existing,
        &package_name,
        request.resource_id,
        next_credential_revision,
    )
    .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    merge_database_section(&mut next.published_sections, &section)?;
    stage_index_and_artifacts(
        &mut package,
        &mut next,
        Some(&existing),
        &[],
        &ResourceIndexArtifactCommitPolicy::Preserve,
    )
    .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    {
        let _admitted = enter().ok_or_else(|| {
            authority_error(ResourceDatabaseAuthorityErrorKind::CommitAdmissionDenied)
        })?;
        replace_package(request.credential_path, &package)
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::WriteFailed))?;
    }
    if let Some(previous) = previous {
        remove_unreferenced_old_artifacts(&root, &next.published_sections, &previous, &section);
    }
    Ok(ResourceDatabaseCommitResult {
        section,
        database_document,
        credential_revision: next_credential_revision,
        wrote_credential: true,
    })
}

/// Publishes already-written managed artifacts. Both paths must exactly match
/// [`database_index_relative_paths`], and both files are verified before the
/// YCR CAS. This is the integration entry for executors that stream copies to
/// disk page by page.
pub fn publish_resource_database_index(
    request: ResourceDatabasePublishRequest<'_>,
) -> Result<ResourceDatabaseCommitResult, ResourceDatabaseAuthorityError> {
    if !request.credential_path.is_absolute()
        || request.resource_id == 0
        || request.expected_source.validate().is_err()
        || request.classification_id.trim().is_empty()
        || request.entry_count == 0
        || request.indexed_at_unix_ms == 0
        || request.resource_copy.validate().is_err()
        || request.database.validate().is_err()
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let paths = database_index_relative_paths(
        &request.expected_source.item_id,
        &request.expected_source.source_sha256,
        request.ingest_id,
    )?;
    if request.resource_copy.relative_ref != paths.resource_copy_relative_ref
        || request.database.relative_ref != paths.database_relative_ref
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
        ));
    }
    let _lock = lock_and_recover(request.credential_path)?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != request.resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let existing = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::FormalItemMissing))?;
    let root = package_root(request.credential_path)?;
    let current_source = resolve_current_source(
        &root,
        request.resource_id,
        formal_item(&existing.items, &request.expected_source.item_id)?,
        &request.expected_source.source_relative_ref,
    )?;
    if current_source != *request.expected_source {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::FormalItemChanged,
        ));
    }
    verify_artifact_binding(&root, &request.resource_copy)?;
    verify_artifact_binding(&root, &request.database)?;
    let database_bytes = read_bounded(
        &resolve_portable_file(&root, &request.database.relative_ref)?,
        ARTIFACT_MAX_BYTES,
    )?;
    let database_document = serde_json::from_slice::<ResourceDatabaseDocument>(&database_bytes)
        .map_err(|_| {
            authority_error(ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid)
        })?;
    database_document.validate().map_err(|_| {
        authority_error(ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid)
    })?;
    if database_document.source != current_source
        || database_document.classification_id != request.classification_id
        || database_document.indexed_at_unix_ms != request.indexed_at_unix_ms
        || database_document.entries.len() as u64 != request.entry_count
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid,
        ));
    }
    let (previous, repairing_invalid) = match database_section_for_item(
        &existing.published_sections,
        &request.expected_source.item_id,
    ) {
        Ok(previous) => (previous, false),
        Err(ResourceDatabaseAuthorityErrorKind::SectionInvalid)
            if raw_database_section_fence(
                &existing.published_sections,
                &request.expected_source.item_id,
            )
            .as_deref()
                == request.expected_previous_section_sha256 =>
        {
            (None, true)
        }
        Err(kind) => return Err(authority_error(kind)),
    };
    match (&previous, request.expected_previous_section_sha256) {
        (None, None) => {}
        (None, Some(_)) if repairing_invalid => {}
        (Some(section), Some(expected)) if section.section_sha256 == expected => {}
        _ => {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::CompletionConflict,
            ));
        }
    }
    let mut section = ResourceDatabaseIndexSection {
        schema_id: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
        publication_revision: previous
            .as_ref()
            .map_or(Some(1), |section| {
                section.publication_revision.checked_add(1)
            })
            .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::Overflow))?,
        source: current_source,
        resource_copy: request.resource_copy,
        database: request.database,
        database_schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
        classification_id: request.classification_id.to_owned(),
        entry_count: request.entry_count,
        indexed_at_unix_ms: request.indexed_at_unix_ms,
        section_sha256: String::new(),
    };
    section.section_sha256 = resource_database_index_section_sha256(&section)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
    section
        .validate()
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;

    let next_credential_revision = package
        .credential
        .credential_revision
        .checked_add(1)
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::Overflow))?;
    package.credential.credential_revision = next_credential_revision;
    package.credential.updated_at_unix_ms = request.indexed_at_unix_ms;
    package.manifest.credential_revision = next_credential_revision;
    let package_name = existing.source_snapshot.package_name.clone();
    let mut next = crate::index_document::rebind_resource_index_document_source(
        &existing,
        &package_name,
        request.resource_id,
        next_credential_revision,
    )
    .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    merge_database_section(&mut next.published_sections, &section)?;
    stage_index_and_artifacts(
        &mut package,
        &mut next,
        Some(&existing),
        &[],
        &ResourceIndexArtifactCommitPolicy::Preserve,
    )
    .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    replace_package(request.credential_path, &package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::WriteFailed))?;
    if let Some(previous) = previous {
        remove_unreferenced_old_artifacts(&root, &next.published_sections, &previous, &section);
    }
    Ok(ResourceDatabaseCommitResult {
        section,
        database_document,
        credential_revision: next_credential_revision,
        wrote_credential: true,
    })
}

pub fn read_resource_database_document(
    credential_path: &Path,
    resource_id: u64,
    item_id: &str,
) -> Result<Option<ResourceDatabaseDocument>, ResourceDatabaseAuthorityError> {
    Ok(
        read_resource_database_published_document(credential_path, resource_id, item_id)?
            .map(|published| published.document),
    )
}

/// Reads exactly one published database document together with the authority
/// section that published it. This deliberately avoids the package-wide
/// enumeration path used by the disposable central query cache.
pub fn read_resource_database_published_document(
    credential_path: &Path,
    resource_id: u64,
    item_id: &str,
) -> Result<Option<ResourceDatabasePublishedDocument>, ResourceDatabaseAuthorityError> {
    if !credential_path.is_absolute() || resource_id == 0 || item_id.trim().is_empty() {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let document = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    let Some(section) = database_section_for_item(&document.published_sections, item_id)
        .map_err(authority_error)?
    else {
        return Ok(None);
    };
    let root = package_root(credential_path)?;
    let current_source = resolve_current_source(
        &root,
        resource_id,
        formal_item(&document.items, item_id)?,
        &section.source.source_relative_ref,
    )?;
    if current_source != section.source {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::FormalItemChanged,
        ));
    }
    verify_section_artifacts(&root, &section).map_err(authority_error)?;
    let database = read_database_document_at(&root, &section)?;
    Ok(Some(ResourceDatabasePublishedDocument {
        section,
        document: database,
        credential_revision: package.credential.credential_revision,
    }))
}

/// Read the credential's current generation for a compare-and-swap. This is
/// not a completion proof: opening a published document also verifies its source and artifacts.
pub fn read_resource_database_publication_head(
    credential_path: &Path,
    resource_id: u64,
    item_id: &str,
) -> Result<Option<ResourceDatabaseIndexSection>, ResourceDatabaseAuthorityError> {
    if !credential_path.is_absolute() || resource_id == 0 || item_id.trim().is_empty() {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let document = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::FormalItemMissing))?;
    formal_item(&document.items, item_id)?;
    database_section_for_item(&document.published_sections, item_id).map_err(authority_error)
}

/// Results are per item, including any malformed or duplicate section.
pub type ResourceDatabasePublicationHeads =
    BTreeMap<String, Result<ResourceDatabaseIndexSection, ResourceDatabaseAuthorityErrorKind>>;

/// A list view reads one credential, not the whole source and artifacts for
/// every item. A broken section with a known owner does not hide its siblings.
pub fn read_resource_database_publication_heads(
    credential_path: &Path,
    resource_id: u64,
) -> Result<ResourceDatabasePublicationHeads, ResourceDatabaseAuthorityError> {
    let _lock = lock_and_recover(credential_path)?;
    let pkg = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if pkg.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let mut result = BTreeMap::new();
    let Some(doc) = read_existing_index_document(&pkg)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
    else {
        return Ok(result);
    };
    for raw in &doc.published_sections {
        if raw["schema_id"] != RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID {
            continue;
        }
        let id = raw
            .pointer("/source/item_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
        let section = serde_json::from_value::<ResourceDatabaseIndexSection>(raw.clone())
            .ok()
            .filter(|section| section.validate().is_ok())
            .ok_or(ResourceDatabaseAuthorityErrorKind::SectionInvalid);
        result
            .entry(id.to_owned())
            .and_modify(|old| *old = Err(ResourceDatabaseAuthorityErrorKind::SectionInvalid))
            .or_insert(section);
    }
    Ok(result)
}

/// Enumerates verified contents for rebuilding a disposable search cache.
pub fn read_all_resource_database_documents(
    credential_path: &Path,
    resource_id: u64,
) -> Result<Vec<ResourceDatabasePublishedDocument>, ResourceDatabaseAuthorityError> {
    if !credential_path.is_absolute() || resource_id == 0 {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let Some(document) = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
    else {
        return Ok(Vec::new());
    };
    let root = package_root(credential_path)?;
    let mut publications = Vec::new();
    let mut item_ids = BTreeSet::new();
    for raw in &document.published_sections {
        if raw.get("schema_id").and_then(serde_json::Value::as_str)
            != Some(RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let section = serde_json::from_value::<ResourceDatabaseIndexSection>(raw.clone())
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
        section
            .validate()
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
        if !item_ids.insert(section.source.item_id.clone()) {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::SectionInvalid,
            ));
        }
        let current_source = resolve_current_source(
            &root,
            resource_id,
            formal_item(&document.items, &section.source.item_id)?,
            &section.source.source_relative_ref,
        )?;
        if current_source != section.source {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::FormalItemChanged,
            ));
        }
        verify_section_artifacts(&root, &section).map_err(authority_error)?;
        let database = read_database_document_at(&root, &section)?;
        publications.push(ResourceDatabasePublishedDocument {
            section,
            document: database,
            credential_revision: package.credential.credential_revision,
        });
    }
    publications.sort_by(|left, right| {
        left.section
            .source
            .item_id
            .cmp(&right.section.source.item_id)
    });
    Ok(publications)
}

/// Reads the formal resource-item roster directly from the authorized YCR.
/// Callers use this for the fast database-index gate instead of treating the
/// application catalog projection as a second authority.
pub fn read_resource_database_formal_items(
    credential_path: &Path,
    resource_id: u64,
) -> Result<Vec<ResourceManagerResourceItem>, ResourceDatabaseAuthorityError> {
    if !credential_path.is_absolute() || resource_id == 0 {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let document = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    for item in &document.items {
        item.validate().map_err(|_| {
            authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid)
        })?;
    }
    Ok(document.items)
}

/// Fast start-button projection. It reads only the credential document and
/// its database-index fields; source files, model routes, OCR runtimes and
/// published artifacts are intentionally not touched at this gate.
pub fn read_resource_database_gate_items(
    credential_path: &Path,
    resource_id: u64,
) -> Result<Vec<ResourceDatabaseGateItem>, ResourceDatabaseAuthorityError> {
    if !credential_path.is_absolute() || resource_id == 0 {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    let _lock = lock_and_recover(credential_path)?;
    let package = read_package(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::CredentialMismatch,
        ));
    }
    let document = read_existing_index_document(&package)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid))?;
    project_resource_database_gate_items(&document, resource_id)
}

/// Fast credential-only database completion projection shared by the task gate
/// and catalog hydration. It deliberately validates the typed database section
/// but does not touch source files or material artifacts.
pub(crate) fn project_resource_database_gate_items(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> Result<Vec<ResourceDatabaseGateItem>, ResourceDatabaseAuthorityError> {
    let formal_items = document
        .items
        .iter()
        .map(|item| {
            item.validate().map_err(|_| {
                authority_error(ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid)
            })?;
            Ok((item.item_id.as_str(), item))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    if formal_items.len() != document.items.len() {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::IndexDocumentInvalid,
        ));
    }
    let mut completed = BTreeSet::new();
    let mut encountered = BTreeSet::new();
    for raw in &document.published_sections {
        if raw.get("schema_id").and_then(serde_json::Value::as_str)
            != Some(RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let section = serde_json::from_value::<ResourceDatabaseIndexSection>(raw.clone())
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
        section
            .validate()
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
        let item_id = section.source.item_id.clone();
        let Some(formal_item) = formal_items.get(item_id.as_str()) else {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::SectionInvalid,
            ));
        };
        if !encountered.insert(item_id.clone()) {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::SectionInvalid,
            ));
        }
        let current_item_projection = resource_database_item_projection_sha256(formal_item)?;
        if section.source.item_projection_sha256 != current_item_projection
            || !source_ref_matches(
                resource_id,
                formal_item,
                &section.source.source_relative_ref,
            )
        {
            continue;
        }
        completed.insert(item_id);
    }
    document
        .items
        .iter()
        .cloned()
        .map(|item| {
            let database_indexed = completed.contains(&item.item_id);
            Ok(ResourceDatabaseGateItem {
                item,
                database_indexed,
            })
        })
        .collect()
}

fn lock_and_recover(
    credential_path: &Path,
) -> Result<CredentialFileLock, ResourceDatabaseAuthorityError> {
    let lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::CredentialUnavailable))?;
    Ok(lock)
}

fn formal_item<'a>(
    items: &'a [ResourceManagerResourceItem],
    item_id: &str,
) -> Result<&'a ResourceManagerResourceItem, ResourceDatabaseAuthorityError> {
    items
        .iter()
        .find(|item| item.item_id == item_id)
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::FormalItemMissing))
}

/// Returns one exact file boundary. Labels alone (including containment labels)
/// are not paths: when no machine ref survived, require the original stable ID.
#[must_use]
pub fn resource_database_single_file_ref(
    resource_id: u64,
    item: &ResourceManagerResourceItem,
) -> Option<String> {
    if item.boundary_kind != Some(yichen_contracts::ResourceBoundaryKind::SingleFile) {
        return None;
    }
    let mut boundaries = item
        .source_refs
        .iter()
        .filter(|source| source.role == "resource_boundary");
    if let Some(one) = boundaries.next() {
        return boundaries
            .next()
            .is_none()
            .then(|| one.relative_ref.clone());
    }
    if let [one] = item.source_refs.as_slice() {
        return Some(one.relative_ref.clone());
    }
    if !item.source_refs.is_empty() {
        return None;
    }
    let [label] = item.source_labels.as_slice() else {
        return None;
    };
    let group_candidate = item
        .containing_group
        .as_ref()
        .map(|group| format!("{group}/{label}"));
    std::iter::once(label.clone())
        .chain(group_candidate)
        .find(|candidate| {
            crate::resource_boundary_index::resource_boundary_item_id(resource_id, candidate)
                .ok()
                .as_deref()
                == Some(&item.item_id)
        })
}

fn source_ref_matches(
    resource_id: u64,
    item: &ResourceManagerResourceItem,
    relative: &str,
) -> bool {
    item.source_refs
        .iter()
        .any(|source| source.relative_ref == relative)
        || (item.source_refs.is_empty()
            && resource_database_single_file_ref(resource_id, item).as_deref() == Some(relative))
}

fn resolve_current_source(
    root: &Path,
    resource_id: u64,
    item: &ResourceManagerResourceItem,
    source_relative_ref: &str,
) -> Result<ResourceDatabaseSourceBinding, ResourceDatabaseAuthorityError> {
    if !source_ref_matches(resource_id, item, source_relative_ref) {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::FormalItemMissing,
        ));
    }
    Ok(ResourceDatabaseSourceBinding {
        item_id: item.item_id.clone(),
        item_projection_sha256: resource_database_item_projection_sha256(item)?,
        source_relative_ref: source_relative_ref.to_owned(),
        source_sha256: sha256_file(&resolve_portable_file(root, source_relative_ref)?)?,
    })
}

fn database_section_for_item(
    sections: &[serde_json::Value],
    item_id: &str,
) -> Result<Option<ResourceDatabaseIndexSection>, ResourceDatabaseAuthorityErrorKind> {
    let mut found = None;
    for raw in sections {
        if raw.get("schema_id").and_then(serde_json::Value::as_str)
            != Some(RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID)
        {
            continue;
        }
        if raw
            .pointer("/source/item_id")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|id| id != item_id)
        {
            continue;
        }
        let section = serde_json::from_value::<ResourceDatabaseIndexSection>(raw.clone())
            .map_err(|_| ResourceDatabaseAuthorityErrorKind::SectionInvalid)?;
        section
            .validate()
            .map_err(|_| ResourceDatabaseAuthorityErrorKind::SectionInvalid)?;
        if section.source.item_id == item_id && found.replace(section).is_some() {
            return Err(ResourceDatabaseAuthorityErrorKind::SectionInvalid);
        }
    }
    Ok(found)
}

fn raw_database_section_fence(sections: &[serde_json::Value], item_id: &str) -> Option<String> {
    let mut matching = sections.iter().filter(|raw| {
        raw.get("schema_id").and_then(serde_json::Value::as_str)
            == Some(RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID)
            && raw
                .get("source")
                .and_then(|source| source.get("item_id"))
                .and_then(serde_json::Value::as_str)
                == Some(item_id)
    });
    let raw = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    serde_json::to_vec(raw)
        .ok()
        .map(|bytes| sha256_bytes(&bytes))
}

fn merge_database_section(
    sections: &mut Vec<serde_json::Value>,
    next: &ResourceDatabaseIndexSection,
) -> Result<(), ResourceDatabaseAuthorityError> {
    let mut retained = Vec::with_capacity(sections.len() + 1);
    for raw in sections.drain(..) {
        if raw.get("schema_id").and_then(serde_json::Value::as_str)
            == Some(RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID)
        {
            if raw
                .get("source")
                .and_then(|source| source.get("item_id"))
                .and_then(serde_json::Value::as_str)
                == Some(next.source.item_id.as_str())
            {
                continue;
            }
            let current = serde_json::from_value::<ResourceDatabaseIndexSection>(raw.clone())
                .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
            current
                .validate()
                .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?;
            if current.source.item_id == next.source.item_id {
                continue;
            }
        }
        retained.push(raw);
    }
    retained.push(
        serde_json::to_value(next)
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::SectionInvalid))?,
    );
    *sections = retained;
    Ok(())
}

fn verify_section_artifacts(
    root: &Path,
    section: &ResourceDatabaseIndexSection,
) -> Result<(), ResourceDatabaseAuthorityErrorKind> {
    if !is_managed_resource_copy_ref(&section.resource_copy.relative_ref)
        || !is_managed_database_ref(&section.database.relative_ref)
    {
        return Err(ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid);
    }
    for artifact in [&section.resource_copy, &section.database] {
        let path =
            resolve_portable_file(root, &artifact.relative_ref).map_err(|error| error.kind)?;
        let metadata = fs::metadata(&path)
            .map_err(|_| ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable)?;
        if metadata.len() != artifact.size_bytes
            || sha256_file(&path).map_err(|error| error.kind)? != artifact.sha256
        {
            return Err(ResourceDatabaseAuthorityErrorKind::ArtifactDigestMismatch);
        }
    }
    read_database_document_at(root, section).map_err(|error| error.kind)?;
    Ok(())
}

fn verify_artifact_binding(
    root: &Path,
    artifact: &ResourceDatabaseArtifactBinding,
) -> Result<(), ResourceDatabaseAuthorityError> {
    if !is_managed_artifact_ref(&artifact.relative_ref) {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
        ));
    }
    let path = resolve_portable_file(root, &artifact.relative_ref)?;
    let metadata = fs::metadata(&path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable))?;
    if metadata.len() != artifact.size_bytes || sha256_file(&path)? != artifact.sha256 {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ArtifactDigestMismatch,
        ));
    }
    Ok(())
}

fn read_database_document_at(
    root: &Path,
    section: &ResourceDatabaseIndexSection,
) -> Result<ResourceDatabaseDocument, ResourceDatabaseAuthorityError> {
    if !is_managed_database_ref(&section.database.relative_ref) {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
        ));
    }
    let path = resolve_portable_file(root, &section.database.relative_ref)?;
    let bytes = read_bounded(&path, ARTIFACT_MAX_BYTES)?;
    if bytes.len() as u64 != section.database.size_bytes
        || sha256_bytes(&bytes) != section.database.sha256
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ArtifactDigestMismatch,
        ));
    }
    let document = serde_json::from_slice::<ResourceDatabaseDocument>(&bytes).map_err(|_| {
        authority_error(ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid)
    })?;
    document.validate().map_err(|_| {
        authority_error(ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid)
    })?;
    if document.source != section.source
        || document.classification_id != section.classification_id
        || document.indexed_at_unix_ms != section.indexed_at_unix_ms
        || document.entries.len() as u64 != section.entry_count
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid,
        ));
    }
    Ok(document)
}

fn validate_read_request(
    credential_path: &Path,
    resource_id: u64,
    item_id: &str,
    source_relative_ref: &str,
) -> Result<(), ResourceDatabaseAuthorityError> {
    if !credential_path.is_absolute()
        || resource_id == 0
        || item_id.trim().is_empty()
        || validate_portable_ref(source_relative_ref).is_err()
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn validate_commit_request(
    request: &ResourceDatabaseCommitRequest<'_>,
) -> Result<(), ResourceDatabaseAuthorityError> {
    if !request.credential_path.is_absolute()
        || request.resource_id == 0
        || request.expected_source.validate().is_err()
        || request.classification_id.trim().is_empty()
        || request.classification_id.len() > 256
        || request.resource_copy_bytes.is_empty()
        || request.resource_copy_bytes.len() > ARTIFACT_MAX_BYTES
        || request.entries.is_empty()
        || request.indexed_at_unix_ms == 0
        || request
            .expected_previous_section_sha256
            .is_some_and(|digest| !is_sha256(digest))
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::InvalidRequest,
        ));
    }
    database_index_relative_paths(
        &request.expected_source.item_id,
        &request.expected_source.source_sha256,
        request.ingest_id,
    )?;
    Ok(())
}

fn artifact_binding(
    relative_ref: &str,
    bytes: &[u8],
) -> Result<ResourceDatabaseArtifactBinding, ResourceDatabaseAuthorityError> {
    Ok(ResourceDatabaseArtifactBinding {
        relative_ref: relative_ref.to_owned(),
        sha256: sha256_bytes(bytes),
        size_bytes: u64::try_from(bytes.len())
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::Overflow))?,
    })
}

fn package_root(credential_path: &Path) -> Result<PathBuf, ResourceDatabaseAuthorityError> {
    credential_path
        .parent()
        .ok_or_else(|| authority_error(ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid))?
        .canonicalize()
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid))
}

fn validate_portable_ref(relative_ref: &str) -> Result<(), ResourceDatabaseAuthorityError> {
    let path = Path::new(relative_ref);
    if relative_ref.is_empty()
        || relative_ref.contains('\\')
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
        ));
    }
    Ok(())
}

fn resolve_portable_file(
    root: &Path,
    relative_ref: &str,
) -> Result<PathBuf, ResourceDatabaseAuthorityError> {
    validate_portable_ref(relative_ref)?;
    let relative = Path::new(relative_ref);
    reject_link_like_components(root, relative)?;
    let canonical = root
        .join(relative)
        .canonicalize()
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable))?;
    if !canonical.starts_with(root) || !canonical.is_file() {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
        ));
    }
    Ok(canonical)
}

fn reject_link_like_components(
    root: &Path,
    relative: &Path,
) -> Result<(), ResourceDatabaseAuthorityError> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
            ));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata_is_link_like(&metadata) => {
                return Err(authority_error(
                    ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => {
                return Err(authority_error(
                    ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable,
                ));
            }
        }
    }
    Ok(())
}

fn write_managed_file(
    root: &Path,
    relative_ref: &str,
    bytes: &[u8],
) -> Result<(), ResourceDatabaseAuthorityError> {
    if !is_managed_artifact_ref(relative_ref) {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
        ));
    }
    validate_portable_ref(relative_ref)?;
    let relative = Path::new(relative_ref);
    create_managed_directories(
        root,
        relative.parent().ok_or_else(|| {
            authority_error(ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid)
        })?,
    )?;
    reject_link_like_components(root, relative)?;
    let target = root.join(relative);
    if target.exists() {
        if sha256_file(&target)? == sha256_bytes(bytes) {
            return Ok(());
        }
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::ArtifactDigestMismatch,
        ));
    }
    let temporary = target.with_extension(format!(
        "{}.tmp-{}",
        target
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("data"),
        std::process::id()
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::WriteFailed))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::WriteFailed))?;
        fs::rename(&temporary, &target)
            .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::WriteFailed))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn create_managed_directories(
    root: &Path,
    relative: &Path,
) -> Result<(), ResourceDatabaseAuthorityError> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(authority_error(
                ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
            ));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata_is_link_like(&metadata) || !metadata.is_dir() => {
                return Err(authority_error(
                    ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid,
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|_| {
                    authority_error(ResourceDatabaseAuthorityErrorKind::WriteFailed)
                })?;
            }
            Err(_) => {
                return Err(authority_error(
                    ResourceDatabaseAuthorityErrorKind::WriteFailed,
                ));
            }
        }
    }
    Ok(())
}

fn remove_unreferenced_old_artifacts(
    root: &Path,
    sections: &[serde_json::Value],
    previous: &ResourceDatabaseIndexSection,
    next: &ResourceDatabaseIndexSection,
) {
    let active = sections
        .iter()
        .filter_map(|raw| serde_json::from_value::<ResourceDatabaseIndexSection>(raw.clone()).ok())
        .flat_map(|section| {
            [
                section.resource_copy.relative_ref,
                section.database.relative_ref,
            ]
        })
        .collect::<BTreeSet<_>>();
    for old in [&previous.resource_copy, &previous.database] {
        if old.relative_ref != next.resource_copy.relative_ref
            && old.relative_ref != next.database.relative_ref
            && !active.contains(&old.relative_ref)
            && is_managed_artifact_ref(&old.relative_ref)
            && let Ok(path) = resolve_portable_file(root, &old.relative_ref)
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn is_managed_artifact_ref(value: &str) -> bool {
    is_managed_resource_copy_ref(value) || is_managed_database_ref(value)
}

fn is_managed_resource_copy_ref(value: &str) -> bool {
    is_direct_managed_file(value, RESOURCE_DATABASE_COPY_DIRECTORY, "md")
}

fn is_managed_database_ref(value: &str) -> bool {
    is_direct_managed_file(value, RESOURCE_DATABASE_DIRECTORY, "json")
}

fn is_direct_managed_file(value: &str, directory: &str, extension: &str) -> bool {
    let relative = Path::new(value);
    !value.is_empty()
        && !value.contains('\\')
        && !relative.is_absolute()
        && relative.parent() == Some(Path::new(directory))
        && relative
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| !name.is_empty() && !name.chars().any(char::is_control))
        && relative
            .extension()
            .and_then(|suffix| suffix.to_str())
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(extension))
}

fn read_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, ResourceDatabaseAuthorityError> {
    let metadata = fs::metadata(path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable))?;
    if metadata.len() > max_bytes as u64 {
        return Err(authority_error(
            ResourceDatabaseAuthorityErrorKind::DatabaseDocumentInvalid,
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable))?;
    Ok(bytes)
}

fn sha256_file(path: &Path) -> Result<String, ResourceDatabaseAuthorityError> {
    let mut file = File::open(path)
        .map_err(|_| authority_error(ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| {
            authority_error(ResourceDatabaseAuthorityErrorKind::ArtifactUnavailable)
        })?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

#[cfg(windows)]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

const fn authority_error(
    kind: ResourceDatabaseAuthorityErrorKind,
) -> ResourceDatabaseAuthorityError {
    ResourceDatabaseAuthorityError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        ResourceBoundaryKind, ResourceIndexDocument, ResourceIndexDocumentProvenance,
        ResourceIndexSourceSnapshot, ResourceManagerFactCompleteness,
        ResourceManagerItemScriptFacts, ResourceManagerPackageScriptFacts,
        ResourceManagerSourceRef,
    };

    fn source(item_id: &str) -> ResourceDatabaseSourceBinding {
        ResourceDatabaseSourceBinding {
            item_id: item_id.to_owned(),
            item_projection_sha256: "a".repeat(64),
            source_relative_ref: "source.txt".to_owned(),
            source_sha256: "b".repeat(64),
        }
    }

    fn section(item_id: &str, revision: u64) -> ResourceDatabaseIndexSection {
        let mut section = ResourceDatabaseIndexSection {
            schema_id: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION,
            publication_revision: revision,
            source: source(item_id),
            resource_copy: ResourceDatabaseArtifactBinding {
                relative_ref: format!("{RESOURCE_DATABASE_COPY_DIRECTORY}/copy.md"),
                sha256: "c".repeat(64),
                size_bytes: 4,
            },
            database: ResourceDatabaseArtifactBinding {
                relative_ref: format!("{RESOURCE_DATABASE_DIRECTORY}/database.json"),
                sha256: "d".repeat(64),
                size_bytes: 8,
            },
            database_schema_version: RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION,
            classification_id: "plain_text".to_owned(),
            entry_count: 1,
            indexed_at_unix_ms: revision,
            section_sha256: String::new(),
        };
        section.section_sha256 =
            resource_database_index_section_sha256(&section).expect("section digest");
        section
    }

    fn formal_item(item_id: &str) -> ResourceManagerResourceItem {
        ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec!["source.txt".to_owned()],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: "source.txt".to_owned(),
                role: "candidate_source".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 6,
                modified_at_unix_ms: Some(1),
                inspected_at_unix_ms: 2,
                detected_formats: vec!["txt".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: Default::default(),
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn gate_document() -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Package".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: Some(6),
                captured_at_unix_ms: 2,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: None,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(6),
                observed_at_unix_ms: 2,
                extractor_id: "database.test".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: Default::default(),
            items: vec![formal_item("item-1")],
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "run-1".to_owned(),
                pipeline_id: "resource.database.test".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["database.test".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 2,
            },
        }
    }

    fn current_database_section(
        document: &ResourceIndexDocument,
        item_id: &str,
    ) -> ResourceDatabaseIndexSection {
        let mut current = section(item_id, 1);
        let item = document
            .items
            .iter()
            .find(|item| item.item_id == item_id)
            .expect("formal item");
        current.source.item_projection_sha256 =
            resource_database_item_projection_sha256(item).expect("formal projection digest");
        current.section_sha256 =
            resource_database_index_section_sha256(&current).expect("current section digest");
        current
    }

    #[test]
    fn managed_paths_are_deterministic_narrow_and_portable() {
        let paths = database_index_relative_paths("item/../unsafe", &"a".repeat(64), "run-1")
            .expect("managed paths");
        assert!(
            paths
                .resource_copy_relative_ref
                .starts_with("易辰数据/资源副本/item-")
        );
        assert!(
            paths
                .database_relative_ref
                .starts_with("易辰数据/数据库/item-")
        );
        assert!(!paths.resource_copy_relative_ref.contains(".."));
        assert!(validate_portable_ref(&paths.database_relative_ref).is_ok());
        assert!(validate_portable_ref("易辰数据/数据库/../../outside").is_err());
        assert!(validate_portable_ref("C:/outside").is_err());
        assert!(is_managed_resource_copy_ref("易辰数据/资源副本/copy.md"));
        assert!(is_managed_database_ref("易辰数据/数据库/database.json"));
        assert!(!is_managed_resource_copy_ref(
            "易辰数据/资源副本/.ocr-work/checkpoint/pages/page_000001.md"
        ));
        assert!(!is_managed_artifact_ref(
            "易辰数据/资源副本/.ocr-work/checkpoint/journal.json"
        ));
    }

    #[test]
    fn checkpoint_work_files_cannot_be_adopted_as_formal_artifacts() {
        let root = std::env::temp_dir();
        let mut current = section("item-1", 1);
        current.resource_copy.relative_ref =
            "易辰数据/资源副本/.ocr-work/checkpoint/pages/page_000001.md".to_owned();
        assert_eq!(
            verify_section_artifacts(&root, &current),
            Err(ResourceDatabaseAuthorityErrorKind::ManagedPathInvalid)
        );
    }

    #[test]
    fn first_publication_and_reindex_leave_one_typed_item_section() {
        let mut sections = vec![serde_json::json!({"schema_id": "future.section", "value": 7})];
        let first = section("item-1", 1);
        merge_database_section(&mut sections, &first).expect("first publication");
        assert_eq!(
            database_section_for_item(&sections, "item-1").expect("read first"),
            Some(first)
        );

        let second = section("item-1", 2);
        merge_database_section(&mut sections, &second).expect("reindex publication");
        assert_eq!(
            database_section_for_item(&sections, "item-1").expect("read reindex"),
            Some(second)
        );
        assert_eq!(
            sections.len(),
            2,
            "future section plus one database section"
        );
    }

    #[test]
    fn duplicate_or_digest_mismatched_sections_fail_closed() {
        let valid = section("item-1", 1);
        let raw = serde_json::to_value(&valid).expect("section JSON");
        assert_eq!(
            database_section_for_item(&[raw.clone(), raw], "item-1"),
            Err(ResourceDatabaseAuthorityErrorKind::SectionInvalid)
        );
        let mut corrupt = valid;
        corrupt.classification_id = "changed-without-digest".to_owned();
        let corrupt_raw = serde_json::to_value(corrupt).expect("corrupt JSON");
        assert_eq!(
            database_section_for_item(std::slice::from_ref(&corrupt_raw), "other-item").unwrap(),
            None
        );
        assert!(raw_database_section_fence(std::slice::from_ref(&corrupt_raw), "item-1").is_some());
        assert_eq!(
            database_section_for_item(&[corrupt_raw], "item-1"),
            Err(ResourceDatabaseAuthorityErrorKind::SectionInvalid)
        );
    }

    #[test]
    fn gate_projection_uses_only_validated_typed_database_sections() {
        let mut document = gate_document();
        document.items[0].knowledge_indexed = true;
        let gate = project_resource_database_gate_items(&document, 1).expect("empty section list");
        assert!(
            !gate[0].database_indexed,
            "item booleans are never authority"
        );

        document.items[0].knowledge_indexed = false;
        document.published_sections = vec![
            serde_json::to_value(current_database_section(&document, "item-1"))
                .expect("typed section serializes"),
        ];
        let gate = project_resource_database_gate_items(&document, 1).expect("valid typed section");
        assert!(gate[0].database_indexed);

        document.items[0].source_refs[0].relative_ref = "renamed.txt".to_owned();
        let gate = project_resource_database_gate_items(&document, 1)
            .expect("a stale source is reindexable rather than complete");
        assert!(!gate[0].database_indexed);
        document.items[0].source_refs[0].relative_ref = "source.txt".to_owned();

        let mut malformed = current_database_section(&document, "item-1");
        malformed.classification_id = "tampered".to_owned();
        document.published_sections =
            vec![serde_json::to_value(malformed).expect("tampered section serializes")];
        assert_eq!(
            project_resource_database_gate_items(&document, 1)
                .expect_err("an invalid typed section cannot pass the gate")
                .kind(),
            ResourceDatabaseAuthorityErrorKind::SectionInvalid
        );
    }

    #[test]
    fn formal_item_fence_tracks_structure_but_not_completion_projection() {
        let mut item = formal_item("item-1");
        let initial = resource_database_item_projection_sha256(&item).expect("initial fence");
        item.knowledge_indexed = true;
        assert_eq!(
            resource_database_item_projection_sha256(&item).expect("projected completion fence"),
            initial
        );
        item.source_refs[0].relative_ref = "changed.txt".to_owned();
        assert_ne!(
            resource_database_item_projection_sha256(&item).expect("changed source fence"),
            initial
        );
    }

    #[test]
    fn label_only_file_requires_the_original_identity_not_a_guessed_path() {
        let mut item = formal_item("initial");
        item.source_refs.clear();
        item.containing_group = Some("group".into());
        item.item_id =
            crate::resource_boundary_index::resource_boundary_item_id(17, "group/source.txt")
                .unwrap();
        assert_eq!(
            resource_database_single_file_ref(17, &item).as_deref(),
            Some("group/source.txt")
        );
        assert!(resource_database_single_file_ref(18, &item).is_none());
        item.containing_group = Some("similar".into());
        assert!(resource_database_single_file_ref(17, &item).is_none());
    }
}
