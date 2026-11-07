use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde_json::Value;
use yichen_contracts::{
    RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID, ResourceIndexPipelineFieldIndexProjection,
    ResourceIndexPublishedSection, ResourceIndexSchemaManifest, ResourceManagerResourceInfo,
    ResourceStage1AcceptedFieldStatus, resource_index_classification_catalog_sha256,
    resource_index_field_catalog_sha256, resource_index_published_data_digest,
    resource_index_published_field_sha256, resource_index_published_index_digest,
    resource_index_schema_manifest_sha256, resource_index_stable_field_key,
    resource_stage1_accepted_canonical_content_sha256,
};

use crate::index_document::rebind_resource_index_document_source;
use crate::manager::read_refreshed_resource_under_credential_lock;
use crate::temporary_index_commit::{
    ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
};
use crate::{CredentialFileLock, read_package, recover_backup, replace_package};

pub struct ObsoleteFieldCleanupRequest<'a> {
    pub credential_path: &'a Path,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub expected_credential_revision: u64,
    /// `None` cleans the package and every item. A non-empty slice cleans only
    /// matching item sections and leaves package-level fields untouched.
    pub item_ids: Option<&'a [String]>,
    pub current_manifests: &'a [ResourceIndexSchemaManifest],
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObsoleteFieldCleanupResult {
    pub resource: ResourceManagerResourceInfo,
    pub removed_field_count: u64,
    pub removed_definition_count: u64,
    /// The credential mutation committed, but its final manager projection
    /// could not be read back. `resource` then remains the fenced source value.
    pub resource_projection_refresh_required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObsoleteFieldCleanupErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    ResourceIdentityChanged,
    ExistingIndexInvalid,
    CurrentSchemaInvalid,
    ItemPublicationWouldBeEmpty,
    DocumentInvalid,
    WriteFailed,
}

pub struct ObsoleteFieldCleanupError {
    kind: ObsoleteFieldCleanupErrorKind,
}

impl ObsoleteFieldCleanupError {
    #[must_use]
    pub const fn kind(&self) -> ObsoleteFieldCleanupErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ObsoleteFieldCleanupErrorKind::InvalidRequest => {
                "resource.obsolete_fields.request_invalid"
            }
            ObsoleteFieldCleanupErrorKind::CredentialUnavailable => {
                "resource.obsolete_fields.credential_unavailable"
            }
            ObsoleteFieldCleanupErrorKind::ResourceIdentityChanged => {
                "resource.obsolete_fields.revision_changed"
            }
            ObsoleteFieldCleanupErrorKind::ExistingIndexInvalid => {
                "resource.obsolete_fields.index_invalid"
            }
            ObsoleteFieldCleanupErrorKind::CurrentSchemaInvalid => {
                "resource.obsolete_fields.current_schema_invalid"
            }
            ObsoleteFieldCleanupErrorKind::ItemPublicationWouldBeEmpty => {
                "resource.obsolete_fields.item_cleanup_would_remove_all_fields"
            }
            ObsoleteFieldCleanupErrorKind::DocumentInvalid => {
                "resource.obsolete_fields.document_invalid"
            }
            ObsoleteFieldCleanupErrorKind::WriteFailed => "resource.obsolete_fields.write_failed",
        }
    }
}

impl fmt::Debug for ObsoleteFieldCleanupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ObsoleteFieldCleanupError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ObsoleteFieldCleanupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ObsoleteFieldCleanupError {}

/// Deletes only fields that a matching current Stage 1 manifest explicitly no
/// longer defines. Unknown sections and definitions that merely changed remain
/// byte-for-byte intact. The enclosing YCR is replaced under its normal lock.
pub fn cleanup_obsolete_resource_fields(
    request: ObsoleteFieldCleanupRequest<'_>,
) -> Result<ObsoleteFieldCleanupResult, ObsoleteFieldCleanupError> {
    cleanup_obsolete_resource_fields_with_reader(
        request,
        read_refreshed_resource_under_credential_lock,
    )
}

fn cleanup_obsolete_resource_fields_with_reader<F>(
    request: ObsoleteFieldCleanupRequest<'_>,
    mut read_refreshed: F,
) -> Result<ObsoleteFieldCleanupResult, ObsoleteFieldCleanupError>
where
    F: FnMut(
        &ResourceManagerResourceInfo,
        &Path,
        u64,
    )
        -> Result<ResourceManagerResourceInfo, yichen_contracts::ResourceManagerSourceIssue>,
{
    validate_request(&request)?;
    let _lock = CredentialFileLock::acquire(request.credential_path)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::CredentialUnavailable))?;
    recover_backup(request.credential_path)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::CredentialUnavailable))?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != request.source_resource.resource_id
        || package.manifest.resource_id != request.source_resource.resource_id
        || package.credential.credential_revision != request.expected_credential_revision
        || package.manifest.credential_revision != request.expected_credential_revision
    {
        return Err(cleanup_error(
            ObsoleteFieldCleanupErrorKind::ResourceIdentityChanged,
        ));
    }

    let Some(existing) = read_existing_index_document(&package)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::ExistingIndexInvalid))?
    else {
        let resource = read_refreshed(
            request.source_resource,
            request.credential_path,
            request.now_unix_ms,
        )
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
        return Ok(ObsoleteFieldCleanupResult {
            resource,
            removed_field_count: 0,
            removed_definition_count: 0,
            resource_projection_refresh_required: false,
        });
    };
    let (removed_field_count, removed_definition_count) = count_obsolete_fields(
        &existing.published_sections,
        request.item_ids,
        request.current_manifests,
    )?;
    if removed_field_count == 0 && removed_definition_count == 0 {
        let resource = read_refreshed(
            request.source_resource,
            request.credential_path,
            request.now_unix_ms,
        )
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
        return Ok(ObsoleteFieldCleanupResult {
            resource,
            removed_field_count: 0,
            removed_definition_count: 0,
            resource_projection_refresh_required: false,
        });
    }

    let next_credential_revision = request
        .expected_credential_revision
        .checked_add(1)
        .ok_or_else(|| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    let mut document = rebind_resource_index_document_source(
        &existing,
        &request.source_resource.package_name,
        request.source_resource.resource_id,
        next_credential_revision,
    )
    .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    apply_obsolete_field_cleanup(
        &mut document.published_sections,
        request.item_ids,
        request.current_manifests,
    )?;
    document
        .validate()
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;

    package.credential.credential_revision = next_credential_revision;
    package.credential.updated_at_unix_ms = request.now_unix_ms;
    package.manifest.credential_revision = next_credential_revision;
    stage_index_and_artifacts(
        &mut package,
        &mut document,
        Some(&existing),
        &[],
        &ResourceIndexArtifactCommitPolicy::Preserve,
    )
    .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    replace_package(request.credential_path, &package)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::WriteFailed))?;
    let (resource, resource_projection_refresh_required) = match read_refreshed(
        request.source_resource,
        request.credential_path,
        request.now_unix_ms,
    ) {
        Ok(resource) => (resource, false),
        Err(_) => (request.source_resource.clone(), true),
    };
    Ok(ObsoleteFieldCleanupResult {
        resource,
        removed_field_count,
        removed_definition_count,
        resource_projection_refresh_required,
    })
}

fn validate_request(
    request: &ObsoleteFieldCleanupRequest<'_>,
) -> Result<(), ObsoleteFieldCleanupError> {
    if request.source_resource.validate().is_err()
        || request.expected_credential_revision == 0
        || request.expected_credential_revision != request.source_resource.credential_revision
        || request.now_unix_ms == 0
        || request.current_manifests.is_empty()
        || request
            .current_manifests
            .iter()
            .any(|manifest| manifest.validate().is_err())
        || request.item_ids.is_some_and(|item_ids| {
            item_ids.is_empty()
                || item_ids
                    .windows(2)
                    .any(|pair| pair[0].as_str() >= pair[1].as_str())
                || item_ids.iter().any(|item_id| {
                    !request
                        .source_resource
                        .items
                        .iter()
                        .any(|item| item.item_id == *item_id)
                })
        })
        || !request.credential_path.is_absolute()
        || Path::new(&request.source_resource.credential_absolute_path) != request.credential_path
        || request.credential_path.parent()
            != Some(Path::new(&request.source_resource.absolute_folder_path))
        || !request
            .credential_path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ycr"))
    {
        return Err(cleanup_error(ObsoleteFieldCleanupErrorKind::InvalidRequest));
    }
    let mut manifest_keys = BTreeSet::new();
    for manifest in request.current_manifests {
        for classification in &manifest.classification_definitions {
            if !manifest_keys.insert((
                manifest.stage_id.as_str(),
                manifest.schema_id.as_str(),
                classification.classification_id.as_str(),
            )) {
                return Err(cleanup_error(
                    ObsoleteFieldCleanupErrorKind::CurrentSchemaInvalid,
                ));
            }
        }
    }
    Ok(())
}

fn count_obsolete_fields(
    sections: &[Value],
    item_ids: Option<&[String]>,
    current_manifests: &[ResourceIndexSchemaManifest],
) -> Result<(u64, u64), ObsoleteFieldCleanupError> {
    let mut removed_fields = 0_u64;
    let mut removed_definitions = 0_u64;
    for raw in sections {
        if raw.get("schema_id").and_then(Value::as_str)
            != Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let Ok(section) = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
        else {
            continue;
        };
        if section.validate().is_err() {
            continue;
        }
        if !section_is_selected(&section, item_ids) {
            continue;
        }
        let Some(current) = current_manifest_for_section(&section, current_manifests) else {
            continue;
        };
        let current_ids = current
            .field_definitions
            .iter()
            .map(|definition| definition.field_id.as_str())
            .collect::<BTreeSet<_>>();
        let retained_field_count = section
            .data
            .accepted
            .fields
            .iter()
            .filter(|field| current_ids.contains(field.field_id.as_str()))
            .count();
        if section.data.accepted.boundary.target_kind
            == yichen_contracts::ResourceStage1PendingResourceTargetKind::Item
            && retained_field_count == 0
            && !section.data.accepted.fields.is_empty()
        {
            return Err(cleanup_error(
                ObsoleteFieldCleanupErrorKind::ItemPublicationWouldBeEmpty,
            ));
        }
        removed_fields = removed_fields
            .checked_add(
                section
                    .data
                    .accepted
                    .fields
                    .iter()
                    .filter(|field| !current_ids.contains(field.field_id.as_str()))
                    .count() as u64,
            )
            .ok_or_else(|| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
        removed_definitions = removed_definitions
            .checked_add(
                section
                    .manifest
                    .field_definitions
                    .iter()
                    .filter(|definition| !current_ids.contains(definition.field_id.as_str()))
                    .count() as u64,
            )
            .ok_or_else(|| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    }
    Ok((removed_fields, removed_definitions))
}

fn apply_obsolete_field_cleanup(
    sections: &mut [Value],
    item_ids: Option<&[String]>,
    current_manifests: &[ResourceIndexSchemaManifest],
) -> Result<(), ObsoleteFieldCleanupError> {
    for raw in sections {
        if raw.get("schema_id").and_then(Value::as_str)
            != Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
        {
            continue;
        }
        let Ok(mut section) = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
        else {
            continue;
        };
        if section.validate().is_err() {
            continue;
        }
        if !section_is_selected(&section, item_ids) {
            continue;
        }
        let Some(current) = current_manifest_for_section(&section, current_manifests) else {
            continue;
        };
        let current_ids = current
            .field_definitions
            .iter()
            .map(|definition| definition.field_id.as_str())
            .collect::<BTreeSet<_>>();
        let original_field_count = section.data.accepted.fields.len();
        let original_definition_count = section.manifest.field_definitions.len();
        section
            .data
            .accepted
            .fields
            .retain(|field| current_ids.contains(field.field_id.as_str()));
        section
            .manifest
            .field_definitions
            .retain(|definition| current_ids.contains(definition.field_id.as_str()));
        section
            .index
            .fields
            .retain(|field| current_ids.contains(field.field_id.as_str()));
        if section.data.accepted.fields.len() == original_field_count
            && section.manifest.field_definitions.len() == original_definition_count
        {
            continue;
        }
        rebuild_section(&mut section)?;
        *raw = serde_json::to_value(section)
            .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    }
    Ok(())
}

fn section_is_selected(
    section: &ResourceIndexPublishedSection,
    item_ids: Option<&[String]>,
) -> bool {
    match item_ids {
        None => true,
        Some(item_ids) => {
            section.data.accepted.boundary.target_kind
                == yichen_contracts::ResourceStage1PendingResourceTargetKind::Item
                && item_ids
                    .binary_search_by(|item_id| {
                        item_id.as_str().cmp(section.data.key.item_id.as_str())
                    })
                    .is_ok()
        }
    }
}

fn current_manifest_for_section<'a>(
    section: &ResourceIndexPublishedSection,
    current_manifests: &'a [ResourceIndexSchemaManifest],
) -> Option<&'a ResourceIndexSchemaManifest> {
    current_manifests.iter().find(|manifest| {
        manifest.stage_id == section.data.key.stage_id
            && manifest.schema_id == section.data.key.schema_id
            && manifest
                .classification_definitions
                .iter()
                .any(|definition| {
                    definition.classification_id == section.data.accepted.classification_id
                })
    })
}

fn rebuild_section(
    section: &mut ResourceIndexPublishedSection,
) -> Result<(), ObsoleteFieldCleanupError> {
    section.manifest.schema_manifest_sha256 =
        resource_index_schema_manifest_sha256(&section.manifest)
            .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    section.data.accepted.schema_manifest_sha256 = section.manifest.schema_manifest_sha256.clone();
    section.data.accepted.canonical_content_sha256 =
        resource_stage1_accepted_canonical_content_sha256(&section.data.accepted)
            .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;

    let next_data_revision = section
        .data
        .data_revision
        .checked_add(1)
        .ok_or_else(|| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    let mut key = section.data.key.clone();
    key.canonical_content_sha256 = section.data.accepted.canonical_content_sha256.clone();
    key.schema_manifest_sha256 = section.manifest.schema_manifest_sha256.clone();
    key.field_catalog_sha256 = resource_index_field_catalog_sha256(&section.manifest)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    key.classification_catalog_sha256 =
        resource_index_classification_catalog_sha256(&section.manifest)
            .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;

    section.data.key = key.clone();
    section.data.data_revision = next_data_revision;
    section.data.data_digest = resource_index_published_data_digest(&section.data)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    section.index.key = key;
    section.index.index_revision = next_data_revision;
    section.index.data_digest = section.data.data_digest.clone();
    for indexed in &mut section.index.fields {
        let accepted = section
            .data
            .accepted
            .fields
            .iter()
            .find(|field| field.field_id == indexed.field_id)
            .ok_or_else(|| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
        let definition = section
            .manifest
            .field_definitions
            .iter()
            .find(|definition| definition.field_id == indexed.field_id)
            .ok_or_else(|| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
        indexed.stable_field_key = resource_index_stable_field_key(
            &section.data.key.stage_id,
            &section.data.key.schema_id,
            &indexed.field_id,
        );
        indexed.projection = definition.index_projection;
        indexed.data_field_sha256 = resource_index_published_field_sha256(accepted)
            .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
        indexed.searchable_value = match (definition.index_projection, accepted.status) {
            (
                ResourceIndexPipelineFieldIndexProjection::Searchable,
                ResourceStage1AcceptedFieldStatus::Value,
            ) => accepted.value.clone(),
            _ => None,
        };
    }
    section.index.index_digest = resource_index_published_index_digest(&section.index)
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))?;
    section
        .validate()
        .map_err(|_| cleanup_error(ObsoleteFieldCleanupErrorKind::DocumentInvalid))
}

const fn cleanup_error(kind: ObsoleteFieldCleanupErrorKind) -> ObsoleteFieldCleanupError {
    ObsoleteFieldCleanupError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID,
        RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION, RESOURCE_MANIFEST_FILE,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION, ResourceBoundaryEntry,
        ResourceBoundaryEntryKind, ResourceBoundaryKind, ResourceBoundaryManifest,
        ResourceCredential, ResourceExtensionDeclaration, ResourceIndexDocument,
        ResourceIndexDocumentProvenance, ResourceIndexPublishedDataRecord,
        ResourceIndexPublishedFieldIndex, ResourceIndexPublishedIndexRecord,
        ResourceIndexPublishedRecordKey, ResourceIndexPublishedSection,
        ResourceIndexSchemaManifest, ResourceIndexSourceLocator, ResourceIndexSourceSnapshot,
        ResourceIndexStageState, ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
        ResourceManagerItemScriptFacts, ResourceManagerPackageLlmSemantics,
        ResourceManagerPackageScriptFacts, ResourceManagerResourceItem, ResourceManagerSourceRef,
        ResourceStage1AcceptedField, ResourceStage1AcceptedFieldStatus,
        ResourceStage1AcceptedReviewRecord, ResourceStage1BoundaryState,
        ResourceStage1PendingResource, ResourceStage1PendingResourceRelation,
        ResourceStage1PendingResourceTargetKind, ResourceStage1PendingResourceVersionState,
        resource_index_classification_catalog_sha256, resource_index_field_catalog_sha256,
        resource_index_published_data_digest, resource_index_published_field_sha256,
        resource_index_published_index_digest, resource_index_schema_manifest_sha256,
        resource_index_stable_field_key, resource_stage1_accepted_canonical_content_sha256,
    };

    use super::*;
    use crate::stage1_direct::{RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID, test_fixtures};
    use crate::temporary_index_commit::{
        ResourceIndexArtifactCommitPolicy, read_existing_index_document, stage_index_and_artifacts,
    };
    use crate::{
        RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE, ResourceCredentialPackage,
        package_files, read_manager_resource_at_credential_path, read_package, write_new_package,
    };

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn fixture_directory(label: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "yichen-obsolete-fields-{label}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create fixture directory");
        path.canonicalize().expect("canonical fixture directory")
    }

    fn field_manifests() -> (ResourceIndexSchemaManifest, ResourceIndexSchemaManifest) {
        let session = test_fixtures::session(yichen_contracts::ResourceStage1SessionStage::Review);
        let mut retained = session.field_catalog[0].clone();
        retained.field_id = "current_title".to_owned();
        retained.display_name = "Current title".to_owned();
        let mut obsolete = retained.clone();
        obsolete.field_id = "obsolete_note".to_owned();
        obsolete.display_name = "Obsolete note".to_owned();
        let classification = session.classification_definitions[0].clone();
        let make = |field_definitions| {
            let mut manifest = ResourceIndexSchemaManifest {
                schema_manifest_sha256: String::new(),
                stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
                schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
                schema_version: u64::from(RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION),
                field_definitions,
                classification_definitions: vec![classification.clone()],
                created_at_unix_ms: 1,
            };
            manifest.schema_manifest_sha256 =
                resource_index_schema_manifest_sha256(&manifest).expect("manifest digest");
            manifest.validate().expect("valid manifest");
            manifest
        };
        let frozen = make(vec![retained.clone(), obsolete]);
        retained.display_name = "Renamed current title".to_owned();
        let current = make(vec![retained]);
        (frozen, current)
    }

    #[test]
    fn credential_without_an_index_is_a_normal_no_change() {
        let root = fixture_directory("no-index");
        let credential_path = root.join("resource.ycr");
        let package = crate::manager::directory_root_package(7, "No index".to_owned(), 1);
        write_new_package(&credential_path, &package).expect("write unindexed credential");
        let source = read_manager_resource_at_credential_path(&credential_path, 2)
            .expect("read unindexed source projection");
        let (_, current) = field_manifests();

        let result = cleanup_obsolete_resource_fields(ObsoleteFieldCleanupRequest {
            credential_path: &credential_path,
            source_resource: &source,
            expected_credential_revision: 1,
            item_ids: None,
            current_manifests: &[current],
            now_unix_ms: 3,
        })
        .expect("an absent index has no obsolete fields");

        assert_eq!(result.removed_field_count, 0);
        assert_eq!(result.removed_definition_count, 0);
        assert!(!result.resource_projection_refresh_required);
        assert_eq!(result.resource, source);
        assert_eq!(
            read_package(&credential_path)
                .expect("credential remains readable")
                .credential
                .credential_revision,
            1
        );
        fs::remove_dir_all(root).expect("remove fixture");
    }

    fn published_section(
        resource_id: u64,
        item_id: &str,
        target_kind: ResourceStage1PendingResourceTargetKind,
        manifest: ResourceIndexSchemaManifest,
    ) -> ResourceIndexPublishedSection {
        let source_fence = test_fixtures::digest('b');
        let boundary = ResourceStage1PendingResource {
            session_id: format!("session_{item_id}"),
            generation: 1,
            candidate_id: item_id.to_owned(),
            draft_revision: 1,
            version_state: ResourceStage1PendingResourceVersionState::Confirmed,
            target_kind,
            parent_candidate_id: (target_kind == ResourceStage1PendingResourceTargetKind::Item)
                .then(|| "package_root".to_owned()),
            mechanical_label: item_id.to_owned(),
            relation: if target_kind == ResourceStage1PendingResourceTargetKind::Package {
                ResourceStage1PendingResourceRelation::Standalone
            } else {
                ResourceStage1PendingResourceRelation::Primary
            },
            containing_group: None,
            source_node_refs: vec![format!("node_{item_id}")],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: ResourceStage1BoundaryState::Ready,
            boundary_note: None,
            source_fence_sha256: source_fence.clone(),
            schema_id: "resource.stage1.pending".to_owned(),
            schema_version: 1,
            writer_run_id: format!("run_{item_id}"),
            writer_revision: 1,
            row_sha256: test_fixtures::digest('c'),
        };
        let fields = manifest
            .field_definitions
            .iter()
            .map(|definition| ResourceStage1AcceptedField {
                field_id: definition.field_id.clone(),
                status: ResourceStage1AcceptedFieldStatus::Value,
                value: Some(json!(format!("value: {}", definition.field_id))),
                provenance: Vec::new(),
                human_decision_ref: None,
            })
            .collect::<Vec<_>>();
        let mut accepted = ResourceStage1AcceptedReviewRecord {
            record_id: format!("record_{item_id}"),
            session_id: boundary.session_id.clone(),
            generation: 1,
            resource_id,
            item_id: item_id.to_owned(),
            stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
            publication_revision: 1,
            source_draft_revision: 1,
            expected_source_revision: 1,
            source_fence_sha256: source_fence.clone(),
            automatic_payload_sha256: test_fixtures::digest('d'),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
            canonical_content_sha256: String::new(),
            boundary,
            identity: json!({"name": item_id}),
            identity_provenance: Vec::new(),
            identity_human_decision_ref: None,
            classification_id: manifest.classification_definitions[0]
                .classification_id
                .clone(),
            classification_provenance: Vec::new(),
            classification_human_decision_ref: None,
            fields,
            reviewed_at_unix_ms: 1,
        };
        accepted.canonical_content_sha256 =
            resource_stage1_accepted_canonical_content_sha256(&accepted).expect("accepted digest");
        let key = ResourceIndexPublishedRecordKey {
            record_id: accepted.record_id.clone(),
            resource_id,
            item_id: item_id.to_owned(),
            stage_id: accepted.stage_id.clone(),
            schema_id: manifest.schema_id.clone(),
            schema_version: manifest.schema_version,
            publication_revision: 1,
            source_digest: source_fence,
            canonical_content_sha256: accepted.canonical_content_sha256.clone(),
            field_catalog_sha256: resource_index_field_catalog_sha256(&manifest)
                .expect("field catalog digest"),
            classification_catalog_sha256: resource_index_classification_catalog_sha256(&manifest)
                .expect("classification catalog digest"),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
        };
        let mut data = ResourceIndexPublishedDataRecord {
            key: key.clone(),
            data_revision: 1,
            accepted: accepted.clone(),
            representative_image_ref: Some("image-ref".to_owned()),
            source_locators: vec![ResourceIndexSourceLocator {
                relative_ref: if target_kind == ResourceStage1PendingResourceTargetKind::Package {
                    ".".to_owned()
                } else {
                    "source.txt".to_owned()
                },
                kind: if target_kind == ResourceStage1PendingResourceTargetKind::Package {
                    ResourceBoundaryEntryKind::Directory
                } else {
                    ResourceBoundaryEntryKind::File
                },
                size_bytes: (target_kind == ResourceStage1PendingResourceTargetKind::Item)
                    .then_some(1),
                modified_at_unix_ms: None,
            }],
            data_digest: String::new(),
        };
        data.data_digest = resource_index_published_data_digest(&data).expect("data digest");
        let fields = accepted
            .fields
            .iter()
            .map(|field| ResourceIndexPublishedFieldIndex {
                stable_field_key: resource_index_stable_field_key(
                    &accepted.stage_id,
                    &manifest.schema_id,
                    &field.field_id,
                ),
                field_id: field.field_id.clone(),
                projection: manifest
                    .field_definitions
                    .iter()
                    .find(|definition| definition.field_id == field.field_id)
                    .expect("field definition")
                    .index_projection,
                data_field_sha256: resource_index_published_field_sha256(field)
                    .expect("field digest"),
                searchable_value: field.value.clone(),
            })
            .collect();
        let mut index = ResourceIndexPublishedIndexRecord {
            key,
            index_revision: 1,
            data_digest: data.data_digest.clone(),
            identity: accepted.identity.clone(),
            classification_id: accepted.classification_id.clone(),
            fields,
            index_digest: String::new(),
        };
        index.index_digest = resource_index_published_index_digest(&index).expect("index digest");
        let section = ResourceIndexPublishedSection {
            schema_id: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION,
            manifest,
            data,
            index,
        };
        section.validate().expect("valid published section");
        section
    }

    #[test]
    fn item_scope_removes_only_explicitly_obsolete_fields_from_selected_item() {
        let (frozen, current) = field_manifests();
        let item_one = published_section(
            1,
            "item_1",
            ResourceStage1PendingResourceTargetKind::Item,
            frozen.clone(),
        );
        let item_two = published_section(
            1,
            "item_2",
            ResourceStage1PendingResourceTargetKind::Item,
            frozen.clone(),
        );
        let package = published_section(
            1,
            "package_root",
            ResourceStage1PendingResourceTargetKind::Package,
            frozen,
        );
        let future = json!({"schema_id":"future.section","payload":{"old":"preserved"}});
        let mut sections = vec![
            serde_json::to_value(item_one).expect("item one"),
            serde_json::to_value(item_two).expect("item two"),
            serde_json::to_value(package).expect("package"),
            future.clone(),
        ];
        let selected = vec!["item_1".to_owned()];
        apply_obsolete_field_cleanup(&mut sections, Some(&selected), &[current])
            .expect("cleanup selected item");

        let decoded = sections[..3]
            .iter()
            .map(|raw| {
                serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
                    .expect("typed section")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            decoded[0]
                .data
                .accepted
                .fields
                .iter()
                .map(|field| field.field_id.as_str())
                .collect::<Vec<_>>(),
            vec!["current_title"]
        );
        assert_eq!(
            decoded[0].manifest.field_definitions[0].display_name,
            "Current title"
        );
        assert_eq!(
            decoded[0].data.representative_image_ref.as_deref(),
            Some("image-ref")
        );
        assert_eq!(decoded[1].data.accepted.fields.len(), 2);
        assert_eq!(decoded[2].data.accepted.fields.len(), 2);
        assert_eq!(sections[3], future);
        for section in decoded {
            section.validate().expect("rewritten section remains valid");
        }
    }

    #[test]
    fn item_cleanup_that_would_remove_every_field_is_rejected_without_mutation() {
        let (mut frozen, current) = field_manifests();
        frozen
            .field_definitions
            .retain(|definition| definition.field_id == "obsolete_note");
        frozen.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&frozen).expect("frozen manifest digest");
        frozen.validate().expect("single obsolete field manifest");
        let raw = serde_json::to_value(published_section(
            1,
            "item_1",
            ResourceStage1PendingResourceTargetKind::Item,
            frozen,
        ))
        .expect("published section");
        let sections = vec![raw.clone()];

        let error = count_obsolete_fields(&sections, None, &[current])
            .expect_err("an item publication cannot become fieldless");

        assert_eq!(
            error.kind(),
            ObsoleteFieldCleanupErrorKind::ItemPublicationWouldBeEmpty
        );
        assert_eq!(sections, vec![raw]);
    }

    fn document(section: ResourceIndexPublishedSection) -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: Some(1),
                captured_at_unix_ms: 1,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: None,
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(1),
                observed_at_unix_ms: 1,
                extractor_id: "fixture.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: vec![ResourceManagerResourceItem {
                item_id: "item_1".to_owned(),
                source_labels: vec!["source.txt".to_owned()],
                boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                containing_group: None,
                indexing_note: String::new(),
                source_refs: vec![ResourceManagerSourceRef {
                    relative_ref: "source.txt".to_owned(),
                    role: "resource_boundary".to_owned(),
                }],
                script_facts: ResourceManagerItemScriptFacts {
                    total_size_bytes: 1,
                    modified_at_unix_ms: None,
                    inspected_at_unix_ms: 1,
                    detected_formats: vec!["txt".to_owned()],
                    facets: Vec::new(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                    lightweight_technical: None,
                },
                llm_semantics: ResourceManagerItemLlmSemantics::default(),
                knowledge_indexed: false,
                information_indexed: false,
            }],
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: vec![serde_json::to_value(section).expect("published section")],
            index_stage: ResourceIndexStageState::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "fixture_run".to_owned(),
                pipeline_id: "fixture.pipeline".to_owned(),
                pipeline_version: 1,
                script_producers: Vec::new(),
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 1,
            },
        }
    }

    #[test]
    fn credential_cleanup_is_revisioned_reloads_and_preserves_icon_extension() {
        let root = fixture_directory("credential");
        let credential_path = root.join("resource.ycr");
        fs::write(root.join("source.txt"), b"x").expect("source fixture");
        let icon_path = root.join("cover.png");
        fs::write(&icon_path, b"icon").expect("icon fixture");
        let (frozen, current) = field_manifests();
        let mut document = document(published_section(
            1,
            "item_1",
            ResourceStage1PendingResourceTargetKind::Item,
            frozen,
        ));
        let mut package = ResourceCredentialPackage {
            credential: ResourceCredential {
                schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 1,
                credential_revision: 1,
                created_at_unix_ms: 1,
                updated_at_unix_ms: 1,
                display_name: "Fixture".to_owned(),
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry: ".".to_owned(),
                manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
                extensions: BTreeMap::new(),
            },
            manifest: ResourceBoundaryManifest {
                schema_id: "yichen.resource_manifest".to_owned(),
                schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                resource_id: 1,
                credential_revision: 1,
                container_relative_root: ".".to_owned(),
                primary_entry: ".".to_owned(),
                entries: vec![
                    ResourceBoundaryEntry {
                        relative_ref: ".".to_owned(),
                        kind: ResourceBoundaryEntryKind::Directory,
                        media_type: None,
                        size_bytes: None,
                        modified_at_unix_ms: None,
                    },
                    ResourceBoundaryEntry {
                        relative_ref: "source.txt".to_owned(),
                        kind: ResourceBoundaryEntryKind::File,
                        media_type: Some("text/plain".to_owned()),
                        size_bytes: Some(1),
                        modified_at_unix_ms: None,
                    },
                ],
                include_rules: vec!["source.txt".to_owned()],
                exclude_rules: Vec::new(),
                associated_files: Vec::new(),
            },
            extension_metadata: BTreeMap::new(),
        };
        stage_index_and_artifacts(
            &mut package,
            &mut document,
            None,
            &[],
            &ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .expect("stage index extension");
        let icon_extension = serde_json::to_vec(&json!({
            "schema_id": "yichen.resource_user_metadata",
            "schema_version": 2,
            "resource_id": 1,
            "metadata_revision": 1,
            "items": {"item_1": {
                "display_name": null,
                "tags": [],
                "icon_source_path": icon_path.to_string_lossy()
            }}
        }))
        .expect("icon extension");
        package.credential.extensions.insert(
            RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE.to_owned(),
            ResourceExtensionDeclaration {
                metadata_ref: "extensions/yichen-resource-user-metadata-v1.json".to_owned(),
                schema_ref: Some("yichen.resource_user_metadata".to_owned()),
                size_bytes: icon_extension.len() as u64,
            },
        );
        package.extension_metadata.insert(
            RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE.to_owned(),
            icon_extension.clone(),
        );
        package_files(&package).expect("package validates");
        write_new_package(&credential_path, &package).expect("write fixture YCR");
        let source = read_manager_resource_at_credential_path(&credential_path, 2)
            .expect("read source projection");

        let cleaned = cleanup_obsolete_resource_fields_with_reader(
            ObsoleteFieldCleanupRequest {
                credential_path: &credential_path,
                source_resource: &source,
                expected_credential_revision: 1,
                item_ids: None,
                current_manifests: std::slice::from_ref(&current),
                now_unix_ms: 3,
            },
            |_, _, _| Err(yichen_contracts::ResourceManagerSourceIssue::SourceUnreadable),
        )
        .expect("cleanup credential");
        assert_eq!(cleaned.removed_field_count, 1);
        assert!(cleaned.resource_projection_refresh_required);
        assert_eq!(cleaned.resource, source);

        let stored = read_package(&credential_path).expect("read cleaned YCR");
        assert_eq!(
            stored
                .extension_metadata
                .get(RESOURCE_MANAGER_USER_METADATA_EXTENSION_NAMESPACE),
            Some(&icon_extension)
        );
        let stored_document = read_existing_index_document(&stored)
            .expect("decode cleaned document")
            .expect("index document");
        let view = crate::ResourceIndexReadService::read(
            1,
            &stored_document,
            &yichen_contracts::ResourceIndexReadRequest {
                resource_id: 1,
                item_id: None,
                stage_filter: Some(RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned()),
                view_mode: yichen_contracts::ResourceIndexViewMode::CurrentProjection,
            },
            std::slice::from_ref(&current),
        )
        .expect("official reader accepts cleaned credential");
        assert_eq!(view.sections.len(), 1);
        assert_eq!(view.sections[0].fields.len(), 1);
        assert_eq!(
            view.sections[0].fields[0]
                .stable_field_key
                .split(':')
                .next_back(),
            Some("current_title")
        );
        crate::project_stage1_direct_published_roster(&stored_document, 1)
            .expect("published roster remains valid")
            .expect("published roster remains present");

        let refreshed = read_manager_resource_at_credential_path(&credential_path, 4)
            .expect("read committed projection after injected read-back failure");
        assert_eq!(refreshed.credential_revision, 2);
        assert_eq!(refreshed.record_revision, 1);

        let credential_view = crate::ResourceIndexReadService::read_credential(
            &credential_path,
            &yichen_contracts::ResourceIndexReadRequest {
                resource_id: 1,
                item_id: None,
                stage_filter: Some(RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned()),
                view_mode: yichen_contracts::ResourceIndexViewMode::CurrentProjection,
            },
            std::slice::from_ref(&current),
        )
        .expect("credential reader accepts cleaned YCR");
        assert_eq!(credential_view.sections.len(), 1);

        let no_changes = cleanup_obsolete_resource_fields(ObsoleteFieldCleanupRequest {
            credential_path: &credential_path,
            source_resource: &refreshed,
            expected_credential_revision: 2,
            item_ids: None,
            current_manifests: std::slice::from_ref(&current),
            now_unix_ms: 5,
        })
        .expect("unchanged credential still returns a final projection");
        assert_eq!(no_changes.removed_field_count, 0);
        assert!(!no_changes.resource_projection_refresh_required);
        assert_eq!(no_changes.resource, refreshed);

        let conflict = cleanup_obsolete_resource_fields(ObsoleteFieldCleanupRequest {
            credential_path: &credential_path,
            source_resource: &source,
            expected_credential_revision: 1,
            item_ids: None,
            current_manifests: &[current],
            now_unix_ms: 6,
        })
        .expect_err("stale source must be rejected");
        assert_eq!(
            conflict.kind(),
            ObsoleteFieldCleanupErrorKind::ResourceIdentityChanged
        );
        fs::remove_dir_all(root).expect("remove fixture");
    }
}
