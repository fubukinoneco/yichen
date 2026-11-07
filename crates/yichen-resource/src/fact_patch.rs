use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use yichen_contracts::{
    RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, ResourceExtensionDeclaration, ResourceIndexFactKey,
    ResourceIndexFactPatchDisposition, ResourceIndexFactPatchRequest, ResourceIndexFactPatchResult,
    ResourceIndexHumanFactOverride, ResourceIndexStageExecutionMode,
    ResourceIndexStageReceiptStatus, ResourceManagerResourceInfo, RevisionedWriteConflict,
    RevisionedWriteConflictKind, RevisionedWriteResolution,
};

use crate::index_artifacts::validate_existing_artifact_extension;
use crate::temporary_index_commit::{
    TEMPORARY_INDEX_EXTENSION_NAMESPACE, TEMPORARY_INDEX_EXTENSION_REF,
};
use crate::{
    CredentialFileLock, decode_resource_index_document, encode_resource_index_document,
    package_files, read_package, recover_backup, replace_package,
};

pub struct ResourceIndexFactPatchCommitRequest<'a> {
    pub credential_path: &'a Path,
    /// Current catalog projection. The core binds its entry, resource,
    /// credential and fact-source identities before touching the YCR.
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub patch: ResourceIndexFactPatchRequest,
    pub now_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceIndexFactPatchCommitResult {
    /// The untouched catalog revision supplied by `source_resource`, returned
    /// solely for the caller's later storage CAS. It is not the fact revision.
    pub source_record_revision: u64,
    pub credential_revision: u64,
    pub credential_updated_at_unix_ms: u64,
    pub index_stage: yichen_contracts::ResourceIndexStageState,
    pub items: Vec<yichen_contracts::ResourceManagerResourceItem>,
    pub patch: ResourceIndexFactPatchResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexFactPatchCommitErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    ResourceIdentityChanged,
    SourceSnapshotChanged,
    IndexUnavailable,
    ExistingIndexInvalid,
    PatchTargetUnavailable,
    ScriptFactImmutable,
    UnknownFact,
    UnknownClassification,
    DocumentInvalid,
    WriteFailed,
}

pub struct ResourceIndexFactPatchCommitError {
    kind: ResourceIndexFactPatchCommitErrorKind,
}

impl ResourceIndexFactPatchCommitError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexFactPatchCommitErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceIndexFactPatchCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceIndexFactPatchCommitError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceIndexFactPatchCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource index fact patch error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexFactPatchCommitError {}

/// Applies a human fact/classification edit directly to the authoritative YCR.
///
/// This is deliberately separate from index-generation commits: a metadata
/// edit must not re-run source discovery or compare a directory timestamp that
/// the YCR write itself changes. Catalog persistence remains a caller-owned
/// second CAS step.
pub fn commit_resource_index_fact_patch(
    request: ResourceIndexFactPatchCommitRequest<'_>,
) -> Result<ResourceIndexFactPatchCommitResult, ResourceIndexFactPatchCommitError> {
    validate_request(&request)?;

    let _lock = CredentialFileLock::acquire(request.credential_path)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::CredentialUnavailable))?;
    recover_backup(request.credential_path)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::CredentialUnavailable))?;
    let mut package = read_package(request.credential_path)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::CredentialUnavailable))?;

    if package.credential.resource_id != request.source_resource.resource_id
        || package.manifest.resource_id != request.source_resource.resource_id
        || package.credential.credential_revision != request.source_resource.credential_revision
        || package.manifest.credential_revision != request.source_resource.credential_revision
    {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::ResourceIdentityChanged,
        ));
    }

    let declaration = package
        .credential
        .extensions
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
        .ok_or_else(|| patch_error(ResourceIndexFactPatchCommitErrorKind::IndexUnavailable))?;
    let index_bytes = package
        .extension_metadata
        .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
        .ok_or_else(|| patch_error(ResourceIndexFactPatchCommitErrorKind::ExistingIndexInvalid))?;
    if declaration.metadata_ref != TEMPORARY_INDEX_EXTENSION_REF
        || declaration.schema_ref.as_deref() != Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID)
        || declaration.size_bytes != index_bytes.len() as u64
    {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::ExistingIndexInvalid,
        ));
    }
    let mut document = decode_resource_index_document(index_bytes)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::ExistingIndexInvalid))?;
    for reference in &document.artifact_refs {
        validate_existing_artifact_extension(&package, reference).map_err(|()| {
            patch_error(ResourceIndexFactPatchCommitErrorKind::ExistingIndexInvalid)
        })?;
    }
    for orphan in &document.orphaned_artifacts {
        validate_existing_artifact_extension(&package, &orphan.reference).map_err(|()| {
            patch_error(ResourceIndexFactPatchCommitErrorKind::ExistingIndexInvalid)
        })?;
    }

    let Some(current_snapshot) = document.index_stage.fact_snapshot.as_ref() else {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::PatchTargetUnavailable,
        ));
    };
    if document.index_stage.execution_mode == ResourceIndexStageExecutionMode::LegacyMonolith {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::PatchTargetUnavailable,
        ));
    }
    if document.source_snapshot.credential_revision != current_snapshot.credential_revision
        || document.source_snapshot.credential_revision > package.credential.credential_revision
        || document.source_snapshot.package_name != request.source_resource.package_name
        || request.source_resource.index_stage != document.index_stage
    {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::SourceSnapshotChanged,
        ));
    }

    if request.patch.precondition.expected_revision != current_snapshot.revision
        || request.patch.expected_document_revision != document.document_revision
        || request.patch.expected_generation != current_snapshot.generation
    {
        return revision_conflict(
            &request.patch,
            request.source_resource.record_revision,
            package.credential.credential_revision,
            package.credential.updated_at_unix_ms,
            document.document_revision,
            current_snapshot.revision,
            request.source_resource.index_stage.clone(),
            document.items.clone(),
        );
    }

    let original_artifact_refs = document.artifact_refs.clone();
    let original_orphaned_artifacts = document.orphaned_artifacts.clone();
    let original_artifact_extensions = artifact_extension_state(&package, &document);
    apply_patch(&mut document, &request.patch, request.now_unix_ms)?;
    if document.artifact_refs != original_artifact_refs
        || document.orphaned_artifacts != original_orphaned_artifacts
        || artifact_extension_state(&package, &document) != original_artifact_extensions
    {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::DocumentInvalid,
        ));
    }

    let next_credential_revision = package
        .credential
        .credential_revision
        .checked_add(1)
        .ok_or_else(|| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    package.credential.credential_revision = next_credential_revision;
    package.credential.updated_at_unix_ms = request.now_unix_ms;
    package.manifest.credential_revision = next_credential_revision;

    let encoded = encode_resource_index_document(&document)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    package.credential.extensions.insert(
        TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
        ResourceExtensionDeclaration {
            metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
            schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
            size_bytes: encoded.len() as u64,
        },
    );
    package
        .extension_metadata
        .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), encoded);
    package_files(&package)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;

    let snapshot = document
        .index_stage
        .fact_snapshot
        .clone()
        .expect("validated staged fact snapshot");
    let patch = ResourceIndexFactPatchResult {
        disposition: ResourceIndexFactPatchDisposition::Applied,
        document_revision: document.document_revision,
        snapshot: Some(snapshot),
        conflict: None,
    };
    patch
        .validate_against(&request.patch)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    replace_package(request.credential_path, &package)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::WriteFailed))?;

    Ok(ResourceIndexFactPatchCommitResult {
        source_record_revision: request.source_resource.record_revision,
        credential_revision: next_credential_revision,
        credential_updated_at_unix_ms: request.now_unix_ms,
        index_stage: document.index_stage,
        items: document.items,
        patch,
    })
}

fn validate_request(
    request: &ResourceIndexFactPatchCommitRequest<'_>,
) -> Result<(), ResourceIndexFactPatchCommitError> {
    if request.now_unix_ms == 0
        || request.source_resource.validate().is_err()
        || request.patch.validate().is_err()
        || request.patch.entry_id != request.source_resource.entry_id
        || Path::new(&request.source_resource.credential_absolute_path) != request.credential_path
        || Path::new(&request.source_resource.absolute_folder_path)
            != request
                .credential_path
                .parent()
                .unwrap_or_else(|| Path::new(""))
        || !request.credential_path.is_absolute()
        || !request
            .credential_path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("ycr"))
    {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::InvalidRequest,
        ));
    }
    let credential_metadata = fs::symlink_metadata(request.credential_path)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::CredentialUnavailable))?;
    let folder_metadata = fs::symlink_metadata(
        request
            .credential_path
            .parent()
            .expect("validated absolute credential parent"),
    )
    .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::CredentialUnavailable))?;
    if !credential_metadata.is_file()
        || credential_metadata.file_type().is_symlink()
        || !folder_metadata.is_dir()
        || folder_metadata.file_type().is_symlink()
    {
        return Err(patch_error(
            ResourceIndexFactPatchCommitErrorKind::CredentialUnavailable,
        ));
    }
    Ok(())
}

fn apply_patch(
    document: &mut yichen_contracts::ResourceIndexDocument,
    request: &ResourceIndexFactPatchRequest,
    now_unix_ms: u64,
) -> Result<(), ResourceIndexFactPatchCommitError> {
    for patch in &request.item_instruction_updates {
        let index = document
            .items
            .binary_search_by(|item| item.item_id.cmp(&patch.item_id))
            .map_err(|_| {
                patch_error(ResourceIndexFactPatchCommitErrorKind::PatchTargetUnavailable)
            })?;
        document.items[index].indexing_note = patch.indexing_note.clone();
    }
    let snapshot = document.index_stage.fact_snapshot.as_mut().ok_or_else(|| {
        patch_error(ResourceIndexFactPatchCommitErrorKind::PatchTargetUnavailable)
    })?;
    let generated_keys = snapshot
        .generated_values
        .iter()
        .map(|fact| ResourceIndexFactKey {
            item_id: fact.item_id.clone(),
            field_id: fact.value.field_id.clone(),
        })
        .collect::<std::collections::BTreeSet<_>>();
    let script_keys = snapshot
        .script_values
        .iter()
        .map(|fact| ResourceIndexFactKey {
            item_id: fact.item_id.clone(),
            field_id: fact.value.field_id.clone(),
        })
        .collect::<std::collections::BTreeSet<_>>();
    let mut human = snapshot
        .human_overrides
        .iter()
        .cloned()
        .map(|fact| {
            (
                ResourceIndexFactKey {
                    item_id: fact.item_id.clone(),
                    field_id: fact.value.field_id.clone(),
                },
                fact,
            )
        })
        .collect::<BTreeMap<_, _>>();

    for patch in &request.field_overrides {
        let key = ResourceIndexFactKey {
            item_id: patch.item_id.clone(),
            field_id: patch.field_id.clone(),
        };
        if script_keys.contains(&key) {
            return Err(patch_error(
                ResourceIndexFactPatchCommitErrorKind::ScriptFactImmutable,
            ));
        }
        if !generated_keys.contains(&key) {
            return Err(patch_error(
                ResourceIndexFactPatchCommitErrorKind::UnknownFact,
            ));
        }
        if let Some(replacement) = &patch.replacement {
            human.insert(
                key,
                ResourceIndexHumanFactOverride {
                    item_id: patch.item_id.clone(),
                    value: replacement.clone(),
                    provenance: patch.provenance.clone(),
                },
            );
        } else {
            human.remove(&key);
        }
    }
    snapshot.human_overrides = human.into_values().collect();

    for patch in &request.classification_overrides {
        let index = snapshot
            .classifications
            .binary_search_by(|classification| classification.item_id.cmp(&patch.item_id))
            .map_err(|_| {
                patch_error(ResourceIndexFactPatchCommitErrorKind::UnknownClassification)
            })?;
        snapshot.classifications[index].human_override = patch.replacement.clone();
    }

    snapshot.revision = snapshot
        .revision
        .checked_add(1)
        .ok_or_else(|| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    document.document_revision = document
        .document_revision
        .checked_add(1)
        .ok_or_else(|| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    snapshot
        .validate()
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    let snapshot_sha256 = snapshot
        .canonical_sha256()
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    let receipt = document
        .index_stage
        .receipts
        .facts
        .as_mut()
        .ok_or_else(|| {
            patch_error(ResourceIndexFactPatchCommitErrorKind::PatchTargetUnavailable)
        })?;
    receipt.fact_snapshot_revision = snapshot.revision;
    receipt.fact_snapshot_sha256 = snapshot_sha256;
    receipt.status = if snapshot.is_terminal() {
        ResourceIndexStageReceiptStatus::Completed
    } else {
        ResourceIndexStageReceiptStatus::Blocked
    };
    receipt.completed_at_unix_ms = now_unix_ms;
    document.index_stage.receipts.classifications.clear();
    document.index_stage.receipts.knowledge.clear();
    document
        .validate()
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))
}

#[allow(clippy::too_many_arguments)]
fn revision_conflict(
    request: &ResourceIndexFactPatchRequest,
    source_record_revision: u64,
    credential_revision: u64,
    credential_updated_at_unix_ms: u64,
    document_revision: u64,
    current_fact_revision: u64,
    index_stage: yichen_contracts::ResourceIndexStageState,
    items: Vec<yichen_contracts::ResourceManagerResourceItem>,
) -> Result<ResourceIndexFactPatchCommitResult, ResourceIndexFactPatchCommitError> {
    let patch = ResourceIndexFactPatchResult {
        disposition: ResourceIndexFactPatchDisposition::RevisionConflict,
        document_revision,
        snapshot: None,
        conflict: Some(RevisionedWriteConflict {
            kind: RevisionedWriteConflictKind::RevisionChanged,
            precondition: request.precondition.clone(),
            current_revision: Some(current_fact_revision),
            resolutions: vec![
                RevisionedWriteResolution::Refresh,
                RevisionedWriteResolution::Cancel,
            ],
        }),
    };
    patch
        .validate_against(request)
        .map_err(|_| patch_error(ResourceIndexFactPatchCommitErrorKind::DocumentInvalid))?;
    Ok(ResourceIndexFactPatchCommitResult {
        source_record_revision,
        credential_revision,
        credential_updated_at_unix_ms,
        index_stage,
        items,
        patch,
    })
}

fn artifact_extension_state(
    package: &crate::ResourceCredentialPackage,
    document: &yichen_contracts::ResourceIndexDocument,
) -> BTreeMap<String, (ResourceExtensionDeclaration, Vec<u8>)> {
    document
        .artifact_refs
        .iter()
        .chain(
            document
                .orphaned_artifacts
                .iter()
                .map(|orphan| &orphan.reference),
        )
        .filter_map(|reference| {
            let namespace = reference.extension_namespace.as_ref()?;
            Some((
                namespace.clone(),
                (
                    package.credential.extensions.get(namespace)?.clone(),
                    package.extension_metadata.get(namespace)?.clone(),
                ),
            ))
        })
        .collect()
}

const fn patch_error(
    kind: ResourceIndexFactPatchCommitErrorKind,
) -> ResourceIndexFactPatchCommitError {
    ResourceIndexFactPatchCommitError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_ARTIFACT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID, RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        RESOURCE_MANIFEST_FILE, ResourceBoundaryEntry, ResourceBoundaryEntryKind,
        ResourceBoundaryKind, ResourceBoundaryManifest, ResourceCredential,
        ResourceIndexArtifactKind, ResourceIndexArtifactOrigin, ResourceIndexClassificationFact,
        ResourceIndexClassificationOverridePatch, ResourceIndexClassificationReceipt,
        ResourceIndexClassificationValue, ResourceIndexDocument, ResourceIndexDocumentProvenance,
        ResourceIndexFactOverridePatch, ResourceIndexFactProvenance,
        ResourceIndexFactProvenanceKind, ResourceIndexFactSnapshot, ResourceIndexFactsReceipt,
        ResourceIndexFieldValue, ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue,
        ResourceIndexItemInstructionPatch, ResourceIndexKnowledgeReceipt,
        ResourceIndexScriptFactValue, ResourceIndexSourceSnapshot, ResourceIndexStageReceipts,
        ResourceIndexStageState, ResourceManagerFactCompleteness, ResourceManagerIndexStatus,
        ResourceManagerItemLlmSemantics, ResourceManagerItemScriptFacts,
        ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
        ResourceManagerResourceItem, ResourceManagerSourceRef, RevisionedWritePrecondition,
    };

    use super::*;
    use crate::index_artifacts::{ResourceIndexArtifactCandidate, embedded_artifact};
    use crate::{ResourceCredentialPackage, read_index_artifact, write_new_package};

    #[test]
    fn human_fact_and_classification_edits_are_revisioned_and_preserve_artifacts() {
        let fixture = Fixture::new();
        let original = read_package(&fixture.credential).expect("initial package");
        let original_artifact = artifact_bytes(&original);
        let request = patch_request(
            &fixture.resource,
            vec![field_patch(
                "package.title",
                Some(known_value("package.title", "Edited title")),
            )],
            vec![classification_patch(Some("software.utility"))],
        );
        let applied = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
            credential_path: &fixture.credential,
            source_resource: &fixture.resource,
            patch: request,
            now_unix_ms: 40,
        })
        .expect("apply human patch");

        assert_eq!(applied.credential_revision, 3);
        assert_eq!(
            applied.source_record_revision,
            fixture.resource.record_revision
        );
        assert_eq!(
            applied.patch.disposition,
            ResourceIndexFactPatchDisposition::Applied
        );
        let snapshot = applied.patch.snapshot.as_ref().expect("patched snapshot");
        assert_eq!(snapshot.revision, 4);
        assert_eq!(snapshot.generation, 2);
        assert_eq!(snapshot.credential_revision, 1);
        assert_eq!(snapshot.human_overrides.len(), 1);
        assert_eq!(
            snapshot.classifications[0]
                .human_override
                .as_ref()
                .and_then(|value| value.classification_id.as_deref()),
            Some("software.utility")
        );

        let after_apply = read_package(&fixture.credential).expect("patched package");
        let applied_document = stored_document(&after_apply);
        assert_eq!(applied_document.document_revision, 8);
        assert_eq!(applied.index_stage, applied_document.index_stage);
        assert_eq!(applied_document.source_snapshot.credential_revision, 1);
        assert!(
            applied_document
                .index_stage
                .receipts
                .classifications
                .is_empty()
        );
        assert!(applied_document.index_stage.receipts.knowledge.is_empty());
        let facts = applied_document
            .index_stage
            .receipts
            .facts
            .as_ref()
            .expect("facts receipt");
        assert_eq!(facts.fact_snapshot_revision, 4);
        let expected_digest = applied_document
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("stored fact snapshot")
            .canonical_sha256()
            .expect("snapshot digest");
        assert_eq!(facts.fact_snapshot_sha256, expected_digest);
        assert_eq!(artifact_bytes(&after_apply), original_artifact);
        assert_eq!(
            read_index_artifact(&fixture.credential, "review-1")
                .expect("preserved artifact")
                .body,
            "Locally licensed review body."
        );

        let mut refreshed = fixture.resource.clone();
        refreshed.record_revision += 1;
        refreshed.credential_revision = 3;
        refreshed.credential_updated_at_unix_ms = 40;
        refreshed.index_stage = applied_document.index_stage.clone();
        refreshed.artifact_refs = applied_document.artifact_refs.clone();
        let remove = ResourceIndexFactPatchRequest {
            entry_id: refreshed.entry_id.clone(),
            precondition: RevisionedWritePrecondition {
                target_type: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
                target_id: refreshed.entry_id.clone(),
                expected_revision: 4,
            },
            expected_document_revision: 8,
            expected_generation: 2,
            field_overrides: vec![field_patch("package.title", None)],
            classification_overrides: vec![classification_patch(None)],
            item_instruction_updates: Vec::new(),
        };
        let removed = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
            credential_path: &fixture.credential,
            source_resource: &refreshed,
            patch: remove,
            now_unix_ms: 50,
        })
        .expect("remove human patch");
        let removed_snapshot = removed.patch.snapshot.expect("removed snapshot");
        assert_eq!(removed_snapshot.revision, 5);
        assert_eq!(removed_snapshot.generation, 2);
        assert!(removed_snapshot.human_overrides.is_empty());
        assert!(removed_snapshot.classifications[0].human_override.is_none());
        assert_eq!(
            artifact_bytes(&read_package(&fixture.credential).expect("read patched package")),
            original_artifact
        );
    }

    #[test]
    fn item_instruction_is_persisted_by_the_same_revisioned_ycr_patch() {
        let fixture = Fixture::new();
        let mut request = patch_request(&fixture.resource, Vec::new(), Vec::new());
        request.item_instruction_updates = vec![ResourceIndexItemInstructionPatch {
            item_id: "item-1".to_owned(),
            indexing_note: "Verify the official Japanese title; romanization is not English."
                .to_owned(),
        }];

        let applied = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
            credential_path: &fixture.credential,
            source_resource: &fixture.resource,
            patch: request,
            now_unix_ms: 40,
        })
        .expect("persist item instruction");

        assert_eq!(applied.patch.document_revision, 8);
        assert_eq!(
            applied.patch.snapshot.as_ref().expect("snapshot").revision,
            4
        );
        assert_eq!(
            applied.items[0].indexing_note,
            "Verify the official Japanese title; romanization is not English."
        );
        let stored = read_package(&fixture.credential).expect("patched package");
        assert_eq!(
            stored_document(&stored).items[0].indexing_note,
            applied.items[0].indexing_note
        );
    }

    #[test]
    fn immutable_script_and_unknown_targets_are_rejected_without_writes() {
        let cases = [
            (
                vec![field_patch(
                    "package.size",
                    Some(known_value("package.size", 999)),
                )],
                Vec::new(),
                ResourceIndexFactPatchCommitErrorKind::ScriptFactImmutable,
            ),
            (
                vec![field_patch(
                    "package.unknown",
                    Some(known_value("package.unknown", "value")),
                )],
                Vec::new(),
                ResourceIndexFactPatchCommitErrorKind::UnknownFact,
            ),
            (
                Vec::new(),
                vec![ResourceIndexClassificationOverridePatch {
                    item_id: "missing-item".to_owned(),
                    replacement: Some(classification_value("software.utility")),
                    provenance: human_provenance(),
                }],
                ResourceIndexFactPatchCommitErrorKind::UnknownClassification,
            ),
        ];
        for (field_overrides, classification_overrides, expected) in cases {
            let fixture = Fixture::new();
            let before = fs::read(&fixture.credential).expect("before bytes");
            let request =
                patch_request(&fixture.resource, field_overrides, classification_overrides);
            let error = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
                credential_path: &fixture.credential,
                source_resource: &fixture.resource,
                patch: request,
                now_unix_ms: 40,
            })
            .expect_err("invalid target must fail");
            assert_eq!(error.kind(), expected);
            assert_eq!(
                fs::read(&fixture.credential).expect("read unchanged credential"),
                before
            );
        }
    }

    #[test]
    fn every_cas_fence_returns_the_exact_request_conflict_without_writing() {
        for (fact_revision, document_revision, generation) in [(2, 7, 2), (3, 6, 2), (3, 7, 1)] {
            let fixture = Fixture::new();
            let before = fs::read(&fixture.credential).expect("before bytes");
            let mut request = patch_request(
                &fixture.resource,
                vec![field_patch(
                    "package.title",
                    Some(known_value("package.title", "Edited")),
                )],
                Vec::new(),
            );
            request.precondition.expected_revision = fact_revision;
            request.expected_document_revision = document_revision;
            request.expected_generation = generation;
            let exact_precondition = request.precondition.clone();
            let result = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
                credential_path: &fixture.credential,
                source_resource: &fixture.resource,
                patch: request,
                now_unix_ms: 40,
            })
            .expect("CAS mismatch is a conflict result");
            assert_eq!(
                result.patch.disposition,
                ResourceIndexFactPatchDisposition::RevisionConflict
            );
            let conflict = result.patch.conflict.expect("conflict detail");
            assert_eq!(conflict.precondition, exact_precondition);
            assert_eq!(conflict.current_revision, Some(3));
            assert_eq!(result.credential_revision, 2);
            assert_eq!(
                fs::read(&fixture.credential).expect("read unchanged credential"),
                before
            );
        }
    }

    #[test]
    fn corrupt_v1_and_v2_documents_are_rejected_without_writes() {
        for schema_version in [1_u16, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION] {
            let fixture = Fixture::new();
            let mut package = read_package(&fixture.credential).expect("fixture package");
            let invalid = serde_json::to_vec(&json!({
                "schema_id": RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
                "schema_version": schema_version
            }))
            .expect("invalid document bytes");
            let declaration = package
                .credential
                .extensions
                .get_mut(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
                .expect("index declaration");
            declaration.size_bytes = invalid.len() as u64;
            package
                .extension_metadata
                .insert(TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), invalid);
            replace_package(&fixture.credential, &package).expect("seed invalid index");
            let before = fs::read(&fixture.credential).expect("invalid bytes");
            let error = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
                credential_path: &fixture.credential,
                source_resource: &fixture.resource,
                patch: patch_request(
                    &fixture.resource,
                    vec![field_patch(
                        "package.title",
                        Some(known_value("package.title", "Edited")),
                    )],
                    Vec::new(),
                ),
                now_unix_ms: 40,
            })
            .expect_err("corrupt index must fail");
            assert_eq!(
                error.kind(),
                ResourceIndexFactPatchCommitErrorKind::ExistingIndexInvalid
            );
            assert_eq!(
                fs::read(&fixture.credential).expect("read unchanged credential"),
                before
            );
        }
    }

    #[test]
    fn resource_and_source_identity_mismatches_do_not_touch_the_ycr() {
        let fixture = Fixture::new();
        let before = fs::read(&fixture.credential).expect("before bytes");
        let mut stale_credential = fixture.resource.clone();
        stale_credential.credential_revision = 1;
        let error = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
            credential_path: &fixture.credential,
            source_resource: &stale_credential,
            patch: patch_request(
                &stale_credential,
                vec![field_patch(
                    "package.title",
                    Some(known_value("package.title", "Edited")),
                )],
                Vec::new(),
            ),
            now_unix_ms: 40,
        })
        .expect_err("stale credential identity");
        assert_eq!(
            error.kind(),
            ResourceIndexFactPatchCommitErrorKind::ResourceIdentityChanged
        );
        assert_eq!(
            fs::read(&fixture.credential).expect("read unchanged credential"),
            before
        );

        let mut stale_source = fixture.resource.clone();
        stale_source.package_name = "Different source".to_owned();
        let error = commit_resource_index_fact_patch(ResourceIndexFactPatchCommitRequest {
            credential_path: &fixture.credential,
            source_resource: &stale_source,
            patch: patch_request(
                &stale_source,
                vec![field_patch(
                    "package.title",
                    Some(known_value("package.title", "Edited")),
                )],
                Vec::new(),
            ),
            now_unix_ms: 40,
        })
        .expect_err("stale source identity");
        assert_eq!(
            error.kind(),
            ResourceIndexFactPatchCommitErrorKind::SourceSnapshotChanged
        );
        assert_eq!(
            fs::read(&fixture.credential).expect("read unchanged credential"),
            before
        );
    }

    struct Fixture {
        root: std::path::PathBuf,
        credential: std::path::PathBuf,
        resource: ResourceManagerResourceInfo,
    }

    impl Fixture {
        fn new() -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "yichen-fact-patch-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("fixture clock")
                    .as_nanos(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).expect("fixture root");
            let credential = root.join("resource.ycr");
            let (document, artifact_namespace, artifact_bytes) = staged_document();
            let index_bytes = serde_json::to_vec(&document).expect("index bytes");
            let artifact_ref = document.artifact_refs[0].clone();
            let package = ResourceCredentialPackage {
                credential: ResourceCredential {
                    schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
                    schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                    resource_id: 41,
                    credential_revision: 2,
                    created_at_unix_ms: 10,
                    updated_at_unix_ms: 20,
                    display_name: "Fixture".to_owned(),
                    boundary_kind: ResourceBoundaryKind::Directory,
                    primary_entry: ".".to_owned(),
                    manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
                    extensions: BTreeMap::from([
                        (
                            TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(),
                            ResourceExtensionDeclaration {
                                metadata_ref: TEMPORARY_INDEX_EXTENSION_REF.to_owned(),
                                schema_ref: Some(RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned()),
                                size_bytes: index_bytes.len() as u64,
                            },
                        ),
                        (
                            artifact_namespace.clone(),
                            ResourceExtensionDeclaration {
                                metadata_ref: artifact_ref
                                    .extension_ref
                                    .clone()
                                    .expect("artifact extension ref"),
                                schema_ref: Some(RESOURCE_INDEX_ARTIFACT_SCHEMA_ID.to_owned()),
                                size_bytes: artifact_bytes.len() as u64,
                            },
                        ),
                    ]),
                },
                manifest: ResourceBoundaryManifest {
                    schema_id: "yichen.resource_manifest".to_owned(),
                    schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
                    resource_id: 41,
                    credential_revision: 2,
                    container_relative_root: ".".to_owned(),
                    primary_entry: ".".to_owned(),
                    entries: vec![ResourceBoundaryEntry {
                        relative_ref: ".".to_owned(),
                        kind: ResourceBoundaryEntryKind::Directory,
                        media_type: None,
                        size_bytes: None,
                        modified_at_unix_ms: Some(10),
                    }],
                    include_rules: Vec::new(),
                    exclude_rules: Vec::new(),
                    associated_files: Vec::new(),
                },
                extension_metadata: BTreeMap::from([
                    (TEMPORARY_INDEX_EXTENSION_NAMESPACE.to_owned(), index_bytes),
                    (artifact_namespace, artifact_bytes),
                ]),
            };
            write_new_package(&credential, &package).expect("fixture credential");
            let resource = source_resource(&root, &credential, &document);
            Self {
                root,
                credential,
                resource,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn staged_document() -> (ResourceIndexDocument, String, Vec<u8>) {
        let script_facts = package_script_facts();
        let item = resource_item();
        let script_provenance = provenance(ResourceIndexFactProvenanceKind::Script);
        let model_provenance = provenance(ResourceIndexFactProvenanceKind::ModelGenerated);
        let snapshot = ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 3,
            generation: 2,
            credential_revision: 1,
            source_fingerprint_sha256: "a".repeat(64),
            item_ids: vec!["item-1".to_owned()],
            required_facts: vec![
                ResourceIndexFactKey {
                    item_id: None,
                    field_id: "package.size".to_owned(),
                },
                ResourceIndexFactKey {
                    item_id: None,
                    field_id: "package.title".to_owned(),
                },
            ],
            script_values: vec![ResourceIndexScriptFactValue {
                item_id: None,
                value: known_value("package.size", 100),
                provenance: script_provenance,
            }],
            generated_values: vec![ResourceIndexGeneratedFactValue {
                item_id: None,
                value: known_value("package.title", "Fixture"),
                provenance: model_provenance.clone(),
            }],
            human_overrides: Vec::new(),
            classifications: vec![ResourceIndexClassificationFact {
                item_id: "item-1".to_owned(),
                generated: ResourceIndexClassificationValue {
                    status: ResourceIndexFieldValueStatus::Known,
                    classification_id: Some("software.game".to_owned()),
                    confidence_basis_points: Some(9_000),
                    rationale: Some("Known software package".to_owned()),
                    provenance: model_provenance,
                },
                human_override: None,
            }],
            requires_review: true,
            captured_at_unix_ms: 20,
        };
        let digest = snapshot
            .canonical_sha256()
            .expect("initial snapshot digest");
        let stage = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(snapshot),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(ResourceIndexFactsReceipt {
                    receipt_id: "facts-receipt-1".to_owned(),
                    run_id: "facts-run-1".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 3,
                    fact_snapshot_sha256: digest.clone(),
                    completed_at_unix_ms: 20,
                }),
                classifications: vec![ResourceIndexClassificationReceipt {
                    receipt_id: "classification-receipt-1".to_owned(),
                    run_id: "classification-run-1".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 3,
                    fact_snapshot_sha256: digest.clone(),
                    pipeline_id: "software-game".to_owned(),
                    pipeline_version: 1,
                    item_ids: vec!["item-1".to_owned()],
                    completed_at_unix_ms: 25,
                }],
                knowledge: vec![ResourceIndexKnowledgeReceipt {
                    receipt_id: "knowledge-receipt-1".to_owned(),
                    run_id: "knowledge-run-1".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 3,
                    fact_snapshot_sha256: digest,
                    classification_receipt_ids: vec!["classification-receipt-1".to_owned()],
                    pipeline_id: "knowledge-default".to_owned(),
                    pipeline_version: 1,
                    completed_at_unix_ms: 30,
                }],
            },
        };
        let candidate = ResourceIndexArtifactCandidate {
            artifact_id: "review-1".to_owned(),
            item_id: None,
            field_id: "package.review".to_owned(),
            kind: ResourceIndexArtifactKind::LongFormText,
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: "Review".to_owned(),
            lead: "A preserved review.".to_owned(),
            summary: "Review summary.".to_owned(),
            source_urls: vec!["https://example.com/review".to_owned()],
            body: Some("Locally licensed review body.".to_owned()),
        };
        let (artifact_ref, artifact_bytes) =
            embedded_artifact(&candidate).expect("embedded artifact");
        let artifact_namespace = artifact_ref
            .extension_namespace
            .clone()
            .expect("artifact namespace");
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 7,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: Some(100),
                captured_at_unix_ms: 20,
            },
            package_script_facts: script_facts,
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: vec![item],
            artifact_refs: vec![artifact_ref],
            orphaned_artifacts: Vec::new(),
            published_sections: Vec::new(),
            index_stage: stage,
            provenance: ResourceIndexDocumentProvenance {
                run_id: "index-run-1".to_owned(),
                pipeline_id: "staged-index".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["test-extractor".to_owned()],
                semantic_producers: vec!["fact-model".to_owned()],
                committed_at_unix_ms: 30,
            },
        };
        document.validate().expect("fixture index document");
        (document, artifact_namespace, artifact_bytes)
    }

    fn source_resource(
        root: &Path,
        credential: &Path,
        document: &ResourceIndexDocument,
    ) -> ResourceManagerResourceInfo {
        ResourceManagerResourceInfo {
            entry_id: "entry-1".to_owned(),
            resource_id: 41,
            record_revision: 3,
            package_name: "Fixture".to_owned(),
            absolute_folder_path: root.to_string_lossy().into_owned(),
            credential_absolute_path: credential.to_string_lossy().into_owned(),
            credential_file_name: "resource.ycr".to_owned(),
            credential_revision: 2,
            credential_updated_at_unix_ms: 20,
            credential_modified_at_unix_ms: None,
            credential_size_bytes: None,
            status: ResourceManagerIndexStatus::Indexed,
            source_issue: None,
            index_execution: Default::default(),
            total_size_bytes: Some(100),
            is_latest: None,
            category: None,
            keywords: Vec::new(),
            item_count: 1,
            item_summary: Vec::new(),
            script_facts: document.package_script_facts.clone(),
            llm_semantics: document.package_semantics.clone(),
            items: document.items.clone(),
            user_metadata_by_item_id: Default::default(),
            icon_descriptors_by_item_id: Default::default(),
            information_preview_by_item_id: Default::default(),
            stage2_admissions: Vec::new(),
            artifact_refs: document.artifact_refs.clone(),
            orphaned_artifacts: document.orphaned_artifacts.clone(),
            index_document_revision: Some(document.document_revision),
            index_stage: document.index_stage.clone(),
            indexed_at_unix_ms: Some(30),
            update_detected: None,
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn package_script_facts() -> ResourceManagerPackageScriptFacts {
        ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: None,
            indexed_folder_modified_at_unix_ms: None,
            total_size_bytes: Some(100),
            observed_at_unix_ms: 20,
            extractor_id: "test-extractor".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        }
    }

    fn resource_item() -> ResourceManagerResourceItem {
        ResourceManagerResourceItem {
            item_id: "item-1".to_owned(),
            source_labels: vec!["content.bin".to_owned()],
            boundary_kind: Some(yichen_contracts::ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: "content.bin".to_owned(),
                role: "primary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 100,
                modified_at_unix_ms: Some(10),
                inspected_at_unix_ms: 20,
                detected_formats: vec!["bin".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn patch_request(
        resource: &ResourceManagerResourceInfo,
        field_overrides: Vec<ResourceIndexFactOverridePatch>,
        classification_overrides: Vec<ResourceIndexClassificationOverridePatch>,
    ) -> ResourceIndexFactPatchRequest {
        ResourceIndexFactPatchRequest {
            entry_id: resource.entry_id.clone(),
            precondition: RevisionedWritePrecondition {
                target_type: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
                target_id: resource.entry_id.clone(),
                expected_revision: 3,
            },
            expected_document_revision: 7,
            expected_generation: 2,
            field_overrides,
            classification_overrides,
            item_instruction_updates: Vec::new(),
        }
    }

    fn field_patch(
        field_id: &str,
        replacement: Option<ResourceIndexFieldValue>,
    ) -> ResourceIndexFactOverridePatch {
        ResourceIndexFactOverridePatch {
            item_id: None,
            field_id: field_id.to_owned(),
            replacement,
            provenance: human_provenance(),
        }
    }

    fn classification_patch(
        classification_id: Option<&str>,
    ) -> ResourceIndexClassificationOverridePatch {
        ResourceIndexClassificationOverridePatch {
            item_id: "item-1".to_owned(),
            replacement: classification_id.map(classification_value),
            provenance: human_provenance(),
        }
    }

    fn classification_value(classification_id: &str) -> ResourceIndexClassificationValue {
        ResourceIndexClassificationValue {
            status: ResourceIndexFieldValueStatus::Known,
            classification_id: Some(classification_id.to_owned()),
            confidence_basis_points: Some(10_000),
            rationale: Some("Human classification".to_owned()),
            provenance: human_provenance(),
        }
    }

    fn known_value(field_id: &str, value: impl Into<serde_json::Value>) -> ResourceIndexFieldValue {
        ResourceIndexFieldValue {
            field_id: field_id.to_owned(),
            status: ResourceIndexFieldValueStatus::Known,
            values: vec![value.into()],
            evidence_urls: Vec::new(),
        }
    }

    fn provenance(kind: ResourceIndexFactProvenanceKind) -> ResourceIndexFactProvenance {
        ResourceIndexFactProvenance {
            kind,
            producer_id: match kind {
                ResourceIndexFactProvenanceKind::Script => "test-extractor",
                ResourceIndexFactProvenanceKind::ModelGenerated => "fact-model",
                ResourceIndexFactProvenanceKind::HumanOverride => "identity-local-1",
                ResourceIndexFactProvenanceKind::ReviewPending => "structure-review",
                ResourceIndexFactProvenanceKind::LegacyImport => "legacy-import",
            }
            .to_owned(),
            run_id: (kind == ResourceIndexFactProvenanceKind::ModelGenerated)
                .then(|| "facts-run-1".to_owned()),
            model_ref: (kind == ResourceIndexFactProvenanceKind::ModelGenerated)
                .then(|| "openai/test-model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: 20,
        }
    }

    fn human_provenance() -> ResourceIndexFactProvenance {
        let mut provenance = provenance(ResourceIndexFactProvenanceKind::HumanOverride);
        provenance.recorded_at_unix_ms = 40;
        provenance
    }

    fn stored_document(package: &ResourceCredentialPackage) -> ResourceIndexDocument {
        decode_resource_index_document(
            package
                .extension_metadata
                .get(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
                .expect("stored index bytes"),
        )
        .expect("stored document")
    }

    fn artifact_bytes(package: &ResourceCredentialPackage) -> Vec<u8> {
        package
            .extension_metadata
            .iter()
            .find(|(namespace, _)| {
                namespace.starts_with(
                    crate::index_artifacts::RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX,
                )
            })
            .map(|(_, bytes)| bytes.clone())
            .expect("artifact bytes")
    }
}
