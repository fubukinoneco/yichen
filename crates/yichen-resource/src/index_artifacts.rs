use std::fmt;
use std::path::Path;

use yichen_contracts::{
    RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES, RESOURCE_INDEX_ARTIFACT_SCHEMA_ID,
    RESOURCE_INDEX_ARTIFACT_SCHEMA_VERSION, ResourceIndexArtifactAvailability,
    ResourceIndexArtifactDocument, ResourceIndexArtifactKind, ResourceIndexArtifactOrigin,
    ResourceIndexArtifactRef,
};

use crate::temporary_index_commit::TEMPORARY_INDEX_EXTENSION_NAMESPACE;
use crate::{
    CredentialFileLock, ResourceCredentialPackage, decode_resource_index_document, read_package,
    recover_backup, sha256_hex,
};

pub const RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX: &str =
    "yichen.resource_index_artifact_";
pub const RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX: &str =
    "extensions/yichen-resource-index-artifact-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexArtifactCandidate {
    pub artifact_id: String,
    pub item_id: Option<String>,
    pub field_id: String,
    pub kind: ResourceIndexArtifactKind,
    pub origin: ResourceIndexArtifactOrigin,
    pub title: String,
    pub lead: String,
    pub summary: String,
    pub source_urls: Vec<String>,
    /// `None` deliberately records source metadata without copying full text.
    pub body: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexArtifactReadErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    IndexUnavailable,
    ArtifactUnavailable,
    ArtifactInvalid,
}

pub struct ResourceIndexArtifactReadError {
    kind: ResourceIndexArtifactReadErrorKind,
}

impl ResourceIndexArtifactReadError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexArtifactReadErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceIndexArtifactReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceIndexArtifactReadError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceIndexArtifactReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource index artifact read error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexArtifactReadError {}

pub fn read_index_artifact(
    credential_path: &Path,
    artifact_id: &str,
) -> Result<ResourceIndexArtifactDocument, ResourceIndexArtifactReadError> {
    if artifact_id.is_empty() || artifact_id.len() > 128 {
        return Err(read_error(
            ResourceIndexArtifactReadErrorKind::InvalidRequest,
        ));
    }
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| read_error(ResourceIndexArtifactReadErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| read_error(ResourceIndexArtifactReadErrorKind::CredentialUnavailable))?;
    let package = read_package(credential_path)
        .map_err(|_| read_error(ResourceIndexArtifactReadErrorKind::CredentialUnavailable))?;
    let index_bytes = package
        .extension_metadata
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
        .ok_or_else(|| read_error(ResourceIndexArtifactReadErrorKind::IndexUnavailable))?;
    let document = decode_resource_index_document(index_bytes)
        .map_err(|_| read_error(ResourceIndexArtifactReadErrorKind::IndexUnavailable))?;
    let reference = document
        .artifact_refs
        .binary_search_by(|reference| reference.artifact_id.as_str().cmp(artifact_id))
        .ok()
        .and_then(|index| document.artifact_refs.get(index))
        .or_else(|| {
            document
                .orphaned_artifacts
                .binary_search_by(|orphan| orphan.reference.artifact_id.as_str().cmp(artifact_id))
                .ok()
                .and_then(|index| document.orphaned_artifacts.get(index))
                .map(|orphan| &orphan.reference)
        })
        .ok_or_else(|| read_error(ResourceIndexArtifactReadErrorKind::ArtifactUnavailable))?;
    if reference.availability != ResourceIndexArtifactAvailability::Embedded {
        return Err(read_error(
            ResourceIndexArtifactReadErrorKind::ArtifactUnavailable,
        ));
    }
    let namespace = reference
        .extension_namespace
        .as_ref()
        .ok_or_else(|| read_error(ResourceIndexArtifactReadErrorKind::ArtifactInvalid))?;
    let declaration = package
        .credential
        .extensions
        .get(namespace)
        .ok_or_else(|| read_error(ResourceIndexArtifactReadErrorKind::ArtifactInvalid))?;
    let bytes = package
        .extension_metadata
        .get(namespace)
        .ok_or_else(|| read_error(ResourceIndexArtifactReadErrorKind::ArtifactInvalid))?;
    let artifact = serde_json::from_slice::<ResourceIndexArtifactDocument>(bytes)
        .map_err(|_| read_error(ResourceIndexArtifactReadErrorKind::ArtifactInvalid))?;
    artifact
        .validate()
        .map_err(|_| read_error(ResourceIndexArtifactReadErrorKind::ArtifactInvalid))?;
    let body_sha256 = sha256_hex(artifact.body.as_bytes());
    if !namespace.starts_with(RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX)
        || !declaration
            .metadata_ref
            .starts_with(RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX)
        || declaration.schema_ref.as_deref() != Some(RESOURCE_INDEX_ARTIFACT_SCHEMA_ID)
        || &artifact.reference != reference
        || artifact.reference.extension_ref.as_deref() != Some(declaration.metadata_ref.as_str())
        || artifact.reference.sha256.as_deref() != Some(body_sha256.as_str())
    {
        return Err(read_error(
            ResourceIndexArtifactReadErrorKind::ArtifactInvalid,
        ));
    }
    Ok(artifact)
}

/// Verifies that an embedded artifact reference still resolves to the exact
/// credential extension declared by the index document.
///
/// Writers call this while holding the credential lock before preserving any
/// existing artifact. Keeping this check here gives indexing commits and
/// human fact edits one integrity rule without exposing package internals.
pub(crate) fn validate_existing_artifact_extension(
    package: &ResourceCredentialPackage,
    reference: &ResourceIndexArtifactRef,
) -> Result<(), ()> {
    if reference.availability != ResourceIndexArtifactAvailability::Embedded {
        return Ok(());
    }
    let namespace = reference.extension_namespace.as_deref().ok_or(())?;
    let extension_ref = reference.extension_ref.as_deref().ok_or(())?;
    let declaration = package.credential.extensions.get(namespace).ok_or(())?;
    let bytes = package.extension_metadata.get(namespace).ok_or(())?;
    let artifact =
        serde_json::from_slice::<ResourceIndexArtifactDocument>(bytes).map_err(|_| ())?;
    artifact.validate().map_err(|_| ())?;
    let body_sha256 = sha256_hex(artifact.body.as_bytes());
    if !namespace.starts_with(RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX)
        || !extension_ref.starts_with(RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX)
        || declaration.metadata_ref != extension_ref
        || declaration.schema_ref.as_deref() != Some(RESOURCE_INDEX_ARTIFACT_SCHEMA_ID)
        || declaration.size_bytes != bytes.len() as u64
        || artifact.reference != *reference
        || reference.sha256.as_deref() != Some(body_sha256.as_str())
    {
        return Err(());
    }
    Ok(())
}

pub(crate) fn source_only_reference(
    candidate: &ResourceIndexArtifactCandidate,
) -> Result<ResourceIndexArtifactRef, ()> {
    let reference = ResourceIndexArtifactRef {
        artifact_id: candidate.artifact_id.clone(),
        item_id: candidate.item_id.clone(),
        field_id: candidate.field_id.clone(),
        kind: candidate.kind,
        origin: candidate.origin,
        title: candidate.title.clone(),
        lead: candidate.lead.clone(),
        summary: candidate.summary.clone(),
        source_urls: candidate.source_urls.clone(),
        sha256: None,
        body_bytes: None,
        extension_namespace: None,
        extension_ref: None,
        availability: ResourceIndexArtifactAvailability::SourceOnly,
    };
    reference.validate().map_err(|_| ())?;
    Ok(reference)
}

pub(crate) fn omitted_capacity_reference(
    candidate: &ResourceIndexArtifactCandidate,
) -> Result<ResourceIndexArtifactRef, ()> {
    let body = candidate.body.as_deref().ok_or(())?;
    validate_candidate_body(candidate, body)?;
    let mut reference = source_only_reference_with_content_metadata(candidate, body);
    reference.availability = ResourceIndexArtifactAvailability::OmittedCapacity;
    reference.validate().map_err(|_| ())?;
    Ok(reference)
}

pub(crate) fn embedded_artifact(
    candidate: &ResourceIndexArtifactCandidate,
) -> Result<(ResourceIndexArtifactRef, Vec<u8>), ()> {
    let body = candidate.body.as_deref().ok_or(())?;
    validate_candidate_body(candidate, body)?;
    let locator = sha256_hex(candidate.artifact_id.as_bytes());
    let locator = &locator[..32];
    let mut reference = source_only_reference_with_content_metadata(candidate, body);
    reference.extension_namespace = Some(format!(
        "{RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX}{locator}"
    ));
    reference.extension_ref = Some(format!(
        "{RESOURCE_INDEX_ARTIFACT_EXTENSION_REF_PREFIX}{locator}.json"
    ));
    reference.availability = ResourceIndexArtifactAvailability::Embedded;
    reference.validate().map_err(|_| ())?;
    let artifact = ResourceIndexArtifactDocument {
        schema_id: RESOURCE_INDEX_ARTIFACT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_ARTIFACT_SCHEMA_VERSION,
        reference: reference.clone(),
        body: body.to_owned(),
    };
    artifact.validate().map_err(|_| ())?;
    let bytes = serde_json::to_vec(&artifact).map_err(|_| ())?;
    Ok((reference, bytes))
}

fn source_only_reference_with_content_metadata(
    candidate: &ResourceIndexArtifactCandidate,
    body: &str,
) -> ResourceIndexArtifactRef {
    ResourceIndexArtifactRef {
        artifact_id: candidate.artifact_id.clone(),
        item_id: candidate.item_id.clone(),
        field_id: candidate.field_id.clone(),
        kind: candidate.kind,
        origin: candidate.origin,
        title: candidate.title.clone(),
        lead: candidate.lead.clone(),
        summary: candidate.summary.clone(),
        source_urls: candidate.source_urls.clone(),
        sha256: Some(sha256_hex(body.as_bytes())),
        body_bytes: Some(body.len() as u64),
        extension_namespace: None,
        extension_ref: None,
        availability: ResourceIndexArtifactAvailability::SourceOnly,
    }
}

fn validate_candidate_body(
    candidate: &ResourceIndexArtifactCandidate,
    body: &str,
) -> Result<(), ()> {
    if body.trim().is_empty()
        || body.len() > RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES
        || body.contains('\0')
        // Network material is citation-only at this layer. A caller may store
        // its own licensed/local derivative by declaring the corresponding
        // local or model-generated origin, but cannot silently copy a remote
        // article into a credential.
        || candidate.origin == ResourceIndexArtifactOrigin::ExternalSource
        || candidate.kind == ResourceIndexArtifactKind::StructuredJson
            && serde_json::from_str::<serde_json::Value>(body).is_err()
    {
        return Err(());
    }
    Ok(())
}

const fn read_error(kind: ResourceIndexArtifactReadErrorKind) -> ResourceIndexArtifactReadError {
    ResourceIndexArtifactReadError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_article_bodies_are_citation_only_by_default() {
        let candidate = ResourceIndexArtifactCandidate {
            artifact_id: "remote_article".to_owned(),
            item_id: None,
            field_id: "software.related_article".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ExternalSource,
            title: "Remote article".to_owned(),
            lead: "Citation metadata remains available.".to_owned(),
            summary: "The remote body is deliberately not copied.".to_owned(),
            source_urls: vec!["https://example.com/article".to_owned()],
            body: Some("copied remote article".to_owned()),
        };
        assert!(embedded_artifact(&candidate).is_err());

        let mut citation = candidate;
        citation.body = None;
        source_only_reference(&citation).expect("citation-only reference");
    }
}
