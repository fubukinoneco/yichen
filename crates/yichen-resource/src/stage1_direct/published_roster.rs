//! Trusted recovery of the latest complete Stage 1 boundary roster embedded
//! in a resource credential. The roster is an identity input for reindexing;
//! it never matches items by names, paths, or content similarity.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID, ResourceBoundaryEntryKind, ResourceBoundaryKind,
    ResourceIndexDocument, ResourceIndexPublishedSection, ResourceIndexSourceLocator,
    ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
    ResourceManagerItemNameSemantics, ResourceManagerItemScriptFacts,
    ResourceManagerPackageLlmSemantics, ResourceManagerResourceItem, ResourceManagerSourceRef,
    ResourceStage1AcceptedFieldStatus, ResourceStage1AcceptedReviewRecord,
    ResourceStage1BoundaryState, ResourceStage1PendingResource,
    ResourceStage1PendingResourceRelation, ResourceStage1PendingResourceTargetKind,
    ResourceStage1PendingResourceVersionState,
};

use super::RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID;
use crate::lightweight_technical_facts::collect_resource_boundary_lightweight_technical_facts;
use crate::resource_boundary_index::{
    ResourceBoundaryEntryKind as ScannedBoundaryEntryKind, ResourceBoundaryItemProjection,
    ResourceBoundaryLightweightMetadata,
};
use crate::temporary_index_commit::read_existing_index_document;
use crate::{CredentialFileLock, read_package, recover_backup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1DirectPublishedRosterErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    ResourceMismatch,
    IndexDocumentInvalid,
    PublishedSectionCorrupt,
    RosterInvalid,
}

#[derive(Debug)]
pub struct Stage1DirectPublishedRosterError {
    kind: Stage1DirectPublishedRosterErrorKind,
}

impl Stage1DirectPublishedRosterError {
    #[must_use]
    pub const fn kind(&self) -> Stage1DirectPublishedRosterErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            Stage1DirectPublishedRosterErrorKind::InvalidRequest => {
                "resource.stage1.roster.request_invalid"
            }
            Stage1DirectPublishedRosterErrorKind::CredentialUnavailable => {
                "resource.stage1.roster.credential_unavailable"
            }
            Stage1DirectPublishedRosterErrorKind::ResourceMismatch => {
                "resource.stage1.roster.resource_mismatch"
            }
            Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid => {
                "resource.stage1.roster.index_document_invalid"
            }
            Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt => {
                "resource.stage1.roster.published_section_corrupt"
            }
            Stage1DirectPublishedRosterErrorKind::RosterInvalid => "resource.stage1.roster.invalid",
        }
    }
}

impl fmt::Display for Stage1DirectPublishedRosterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Stage1DirectPublishedRosterError {}

/// One item fact boundary from the current Stage 1 publication roster, or the
/// host-derived package structure container retained for compatibility.
/// `item_id` is credential-owned; locators only rebind it to a local snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stage1DirectPublishedRosterEntry {
    pub item_id: String,
    pub target_kind: ResourceStage1PendingResourceTargetKind,
    pub parent_item_id: Option<String>,
    pub record_id: String,
    pub publication_revision: u64,
    #[serde(skip)]
    pub source_session_id: String,
    #[serde(skip)]
    pub source_generation: u64,
    #[serde(skip)]
    pub source_draft_revision: u64,
    #[serde(skip)]
    pub source_fence_sha256: String,
    #[serde(skip)]
    pub canonical_content_sha256: String,
    pub data_revision: u64,
    pub index_revision: u64,
    pub stage_id: String,
    pub schema_manifest_sha256: String,
    pub reviewed_at_unix_ms: u64,
    pub boundary: ResourceStage1PendingResource,
    pub source_locators: Vec<ResourceIndexSourceLocator>,
}

/// Approved item fact roster selected against the current formal item
/// structure. Individual items may have been accepted in different sessions;
/// unindexed formal items are intentionally absent, and `package` is a
/// host-derived structure container rather than a published fact row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stage1DirectPublishedRoster {
    pub resource_id: u64,
    pub source_document_revision: u64,
    pub source_session_id: String,
    pub source_generation: u64,
    pub source_draft_revision: u64,
    pub source_fence_sha256: String,
    pub package: Stage1DirectPublishedRosterEntry,
    pub items: Vec<Stage1DirectPublishedRosterEntry>,
    pub roster_sha256: String,
}

impl Stage1DirectPublishedRoster {
    pub fn entries(&self) -> impl Iterator<Item = &Stage1DirectPublishedRosterEntry> {
        self.items.iter()
    }
}

/// CAS-visible Stage 1 state for one formal structure. The formal item list is
/// always complete, while `approved_item_ids` is allowed to be empty or partial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Stage1DirectFormalProjectionState {
    pub resource_id: u64,
    pub source_document_revision: u64,
    pub formal_item_ids: Vec<String>,
    pub approved_item_ids: Vec<String>,
    pub projection_sha256: String,
}

/// Reads the authorized credential under the normal YCR file lock and returns
/// its latest direct-publication roster. `Ok(None)` means the credential has no
/// Stage 1 Direct publication yet and must follow the normal A-stage path.
pub fn read_stage1_direct_published_roster(
    credential_path: &Path,
    resource_id: u64,
) -> Result<Option<Stage1DirectPublishedRoster>, Stage1DirectPublishedRosterError> {
    if resource_id == 0 || !credential_path.is_absolute() {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::InvalidRequest,
        ));
    }
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::CredentialUnavailable))?;
    let package = read_package(credential_path)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::ResourceMismatch,
        ));
    }
    let Some(document) = read_existing_index_document(&package)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid))?
    else {
        return Ok(None);
    };
    project_stage1_direct_published_roster(&document, resource_id)
}

/// Reads a complete formal-structure fence even when none or only some of its
/// items have approved Stage 1 facts. This is the source CAS for an exact-item
/// rerun and does not create a second durable representation.
pub fn read_stage1_direct_formal_projection_state(
    credential_path: &Path,
    resource_id: u64,
    formal_items: &[ResourceManagerResourceItem],
) -> Result<Option<Stage1DirectFormalProjectionState>, Stage1DirectPublishedRosterError> {
    if resource_id == 0 || !credential_path.is_absolute() || formal_items.is_empty() {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::InvalidRequest,
        ));
    }
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::CredentialUnavailable))?;
    recover_backup(credential_path)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::CredentialUnavailable))?;
    let package = read_package(credential_path)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::CredentialUnavailable))?;
    if package.credential.resource_id != resource_id {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::ResourceMismatch,
        ));
    }
    let Some(document) = read_existing_index_document(&package)
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid))?
    else {
        return Ok(None);
    };
    project_stage1_direct_formal_projection_state(&document, resource_id, formal_items).map(Some)
}

/// Projects only trusted, typed direct sections. Unknown future sections are
/// ignored, while a malformed section claiming the known schema blocks reuse
/// instead of silently falling back to an older identity roster.
pub fn project_stage1_direct_published_roster(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> Result<Option<Stage1DirectPublishedRoster>, Stage1DirectPublishedRosterError> {
    if document.items.is_empty() {
        return project_stage1_direct_published_roster_for_items(document, resource_id, None);
    }
    let projection = formal_projection(document, resource_id, &document.items)?;
    build_roster(document, resource_id, projection.approved_sections)
}

fn project_stage1_direct_published_roster_for_items(
    document: &ResourceIndexDocument,
    resource_id: u64,
    expected_item_ids: Option<&BTreeSet<String>>,
) -> Result<Option<Stage1DirectPublishedRoster>, Stage1DirectPublishedRosterError> {
    let direct_sections = direct_published_sections(document, resource_id)?;
    let Some(latest_session_id) = direct_sections
        .last()
        .map(|section| section.data.accepted.session_id.clone())
    else {
        return Ok(None);
    };
    let selected = if let Some(expected_item_ids) = expected_item_ids {
        if expected_item_ids.is_empty() {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::RosterInvalid,
            ));
        }
        let mut latest_by_item = BTreeMap::new();
        for section in direct_sections {
            let record = &section.data.accepted;
            if record.boundary.target_kind == ResourceStage1PendingResourceTargetKind::Item
                && expected_item_ids.contains(&record.item_id)
            {
                latest_by_item.insert(record.item_id.clone(), section);
            }
        }
        latest_by_item.into_values().collect::<Vec<_>>()
    } else {
        // Credentials written before the formal structure projection existed
        // have no item roster to fence against. Preserve their atomic-session
        // read semantics until the next normal Stage 1 Direct publication.
        direct_sections
            .into_iter()
            .filter(|section| section.data.accepted.session_id == latest_session_id)
            .collect::<Vec<_>>()
    };
    build_roster(document, resource_id, selected)
}

fn direct_published_sections(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> Result<Vec<ResourceIndexPublishedSection>, Stage1DirectPublishedRosterError> {
    if resource_id == 0 {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::InvalidRequest,
        ));
    }
    let mut direct_sections = Vec::new();
    for raw in &document.published_sections {
        if !is_known_published_section(raw) {
            continue;
        }
        let section = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
            .map_err(|_| {
                roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
            })?;
        section.validate().map_err(|_| {
            roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
        })?;
        if section.data.key.resource_id != resource_id {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::ResourceMismatch,
            ));
        }
        if section.data.key.stage_id == RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID {
            direct_sections.push(section);
        }
    }
    document
        .validate()
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid))?;
    Ok(direct_sections)
}

fn build_roster(
    document: &ResourceIndexDocument,
    resource_id: u64,
    sections: Vec<ResourceIndexPublishedSection>,
) -> Result<Option<Stage1DirectPublishedRoster>, Stage1DirectPublishedRosterError> {
    if sections.is_empty() {
        return Ok(None);
    }
    let head_record = &sections
        .iter()
        .max_by(|left, right| {
            let left = &left.data.accepted;
            let right = &right.data.accepted;
            (
                left.reviewed_at_unix_ms,
                left.publication_revision,
                left.record_id.as_str(),
            )
                .cmp(&(
                    right.reviewed_at_unix_ms,
                    right.publication_revision,
                    right.record_id.as_str(),
                ))
        })
        .expect("non-empty direct publication sections")
        .data
        .accepted;
    let source_session_id = head_record.session_id.clone();
    let source_generation = head_record.generation;
    let source_draft_revision = head_record.source_draft_revision;
    let source_fence_sha256 = head_record.source_fence_sha256.clone();

    let mut entries = BTreeMap::new();
    let mut legacy_package_id = None;
    for section in sections {
        let entry = roster_entry_from_section(&section, resource_id)?;
        match entry.target_kind {
            ResourceStage1PendingResourceTargetKind::Package => {
                if legacy_package_id.replace(entry.item_id).is_some() {
                    return Err(roster_error(
                        Stage1DirectPublishedRosterErrorKind::RosterInvalid,
                    ));
                }
            }
            ResourceStage1PendingResourceTargetKind::Item => {
                if entries.insert(entry.item_id.clone(), entry).is_some() {
                    return Err(roster_error(
                        Stage1DirectPublishedRosterErrorKind::RosterInvalid,
                    ));
                }
            }
        }
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let package_ids = entries
        .values()
        .map(|entry| entry.parent_item_id.as_deref())
        .collect::<BTreeSet<_>>();
    if package_ids.len() != 1 || package_ids.contains(&None) {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    let package_id = package_ids
        .into_iter()
        .next()
        .flatten()
        .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?
        .to_owned();
    if legacy_package_id
        .as_deref()
        .is_some_and(|legacy_id| legacy_id != package_id)
    {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    let first_item = entries
        .values()
        .next()
        .cloned()
        .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    let package = host_package_entry(document, &package_id, &first_item)?;
    entries.insert(package_id.clone(), package.clone());
    validate_roster_graph(&entries)?;
    let items = entries
        .into_iter()
        .filter_map(|(item_id, entry)| (item_id != package_id).then_some(entry))
        .collect::<Vec<_>>();
    let mut roster = Stage1DirectPublishedRoster {
        resource_id,
        source_document_revision: document.document_revision,
        source_session_id,
        source_generation,
        source_draft_revision,
        source_fence_sha256,
        package,
        items,
        roster_sha256: String::new(),
    };
    roster.roster_sha256 = roster_digest(&roster)?;
    Ok(Some(roster))
}

fn roster_entry_from_section(
    section: &ResourceIndexPublishedSection,
    resource_id: u64,
) -> Result<Stage1DirectPublishedRosterEntry, Stage1DirectPublishedRosterError> {
    let record = &section.data.accepted;
    if record.resource_id != resource_id || section.data.source_locators.is_empty() {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    Ok(Stage1DirectPublishedRosterEntry {
        item_id: record.item_id.clone(),
        target_kind: record.boundary.target_kind,
        parent_item_id: record.boundary.parent_candidate_id.clone(),
        record_id: record.record_id.clone(),
        publication_revision: record.publication_revision,
        source_session_id: record.session_id.clone(),
        source_generation: record.generation,
        source_draft_revision: record.source_draft_revision,
        source_fence_sha256: record.source_fence_sha256.clone(),
        canonical_content_sha256: record.canonical_content_sha256.clone(),
        data_revision: section.data.data_revision,
        index_revision: section.index.index_revision,
        stage_id: section.manifest.stage_id.clone(),
        schema_manifest_sha256: section.manifest.schema_manifest_sha256.clone(),
        reviewed_at_unix_ms: record.reviewed_at_unix_ms,
        boundary: record.boundary.clone(),
        source_locators: section.data.source_locators.clone(),
    })
}

fn host_package_entry(
    document: &ResourceIndexDocument,
    package_id: &str,
    first_item: &Stage1DirectPublishedRosterEntry,
) -> Result<Stage1DirectPublishedRosterEntry, Stage1DirectPublishedRosterError> {
    let mut boundary = ResourceStage1PendingResource {
        session_id: first_item.boundary.session_id.clone(),
        generation: first_item.boundary.generation,
        candidate_id: package_id.to_owned(),
        draft_revision: first_item.boundary.draft_revision,
        version_state: ResourceStage1PendingResourceVersionState::Confirmed,
        target_kind: ResourceStage1PendingResourceTargetKind::Package,
        parent_candidate_id: None,
        mechanical_label: document.source_snapshot.package_name.clone(),
        relation: ResourceStage1PendingResourceRelation::Standalone,
        containing_group: None,
        source_node_refs: vec!["formal_structure_root".to_owned()],
        component_refs: Vec::new(),
        attachment_refs: Vec::new(),
        excluded_refs: Vec::new(),
        snapshot_selectors: Vec::new(),
        boundary_state: ResourceStage1BoundaryState::Ready,
        boundary_note: None,
        source_fence_sha256: first_item.boundary.source_fence_sha256.clone(),
        schema_id: first_item.boundary.schema_id.clone(),
        schema_version: first_item.boundary.schema_version,
        writer_run_id: "stage1_structure_host".to_owned(),
        writer_revision: 1,
        row_sha256: String::new(),
    };
    let mut hashable = boundary.clone();
    hashable.row_sha256.clear();
    boundary.row_sha256 = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&hashable)
                .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?
        )
    );
    boundary
        .validate()
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    Ok(Stage1DirectPublishedRosterEntry {
        item_id: package_id.to_owned(),
        target_kind: ResourceStage1PendingResourceTargetKind::Package,
        parent_item_id: None,
        record_id: format!("structure_{}", &boundary.row_sha256[..24]),
        publication_revision: first_item.publication_revision,
        source_session_id: first_item.source_session_id.clone(),
        source_generation: first_item.source_generation,
        source_draft_revision: first_item.source_draft_revision,
        source_fence_sha256: first_item.source_fence_sha256.clone(),
        canonical_content_sha256: boundary.row_sha256.clone(),
        data_revision: first_item.data_revision,
        index_revision: first_item.index_revision,
        stage_id: first_item.stage_id.clone(),
        schema_manifest_sha256: first_item.schema_manifest_sha256.clone(),
        reviewed_at_unix_ms: first_item.reviewed_at_unix_ms,
        boundary,
        source_locators: vec![ResourceIndexSourceLocator {
            relative_ref: ".".to_owned(),
            kind: ResourceBoundaryEntryKind::Directory,
            size_bytes: None,
            modified_at_unix_ms: document.source_snapshot.folder_modified_at_unix_ms,
        }],
    })
}

fn validate_roster_graph(
    entries: &BTreeMap<String, Stage1DirectPublishedRosterEntry>,
) -> Result<(), Stage1DirectPublishedRosterError> {
    if entries.is_empty()
        || entries
            .values()
            .filter(|entry| entry.target_kind == ResourceStage1PendingResourceTargetKind::Package)
            .count()
            != 1
    {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    let package_id = entries
        .values()
        .find(|entry| entry.target_kind == ResourceStage1PendingResourceTargetKind::Package)
        .map(|entry| entry.item_id.as_str())
        .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    for entry in entries.values() {
        match entry.target_kind {
            ResourceStage1PendingResourceTargetKind::Package => {
                if entry.parent_item_id.is_some()
                    || entry.boundary.relation != ResourceStage1PendingResourceRelation::Standalone
                {
                    return Err(roster_error(
                        Stage1DirectPublishedRosterErrorKind::RosterInvalid,
                    ));
                }
            }
            ResourceStage1PendingResourceTargetKind::Item => {
                if !matches!(
                    entry.boundary.relation,
                    ResourceStage1PendingResourceRelation::Primary
                        | ResourceStage1PendingResourceRelation::Attachment
                ) || entry.parent_item_id.as_deref() != Some(package_id)
                {
                    return Err(roster_error(
                        Stage1DirectPublishedRosterErrorKind::RosterInvalid,
                    ));
                }
            }
        }
    }
    for entry in entries.values() {
        let mut seen = BTreeSet::new();
        let mut cursor = Some(entry.item_id.as_str());
        while let Some(item_id) = cursor {
            if !seen.insert(item_id) {
                return Err(roster_error(
                    Stage1DirectPublishedRosterErrorKind::RosterInvalid,
                ));
            }
            cursor = entries
                .get(item_id)
                .and_then(|value| value.parent_item_id.as_deref());
        }
    }
    Ok(())
}

/// Rebuilds the standard catalog projection from the current formal structure
/// plus each item's latest compatible approved section. Unapproved formal
/// items remain visible as their original placeholders.
pub(crate) fn project_stage1_direct_catalog_document(
    document: &mut ResourceIndexDocument,
    resource_id: u64,
) -> Result<Stage1DirectPublishedRoster, Stage1DirectPublishedRosterError> {
    if document.items.is_empty() {
        return project_stage1_direct_catalog_document_for_item_ids(document, resource_id, None);
    }
    let formal_items = document.items.clone();
    project_stage1_direct_catalog_document_for_items(document, resource_id, &formal_items)
}

pub(crate) fn project_stage1_direct_catalog_document_for_items(
    document: &mut ResourceIndexDocument,
    resource_id: u64,
    formal_items: &[ResourceManagerResourceItem],
) -> Result<Stage1DirectPublishedRoster, Stage1DirectPublishedRosterError> {
    if formal_items.is_empty() {
        return project_stage1_direct_catalog_document(document, resource_id);
    }
    let projection = formal_projection(document, resource_id, formal_items)?;
    let roster = build_roster(document, resource_id, projection.approved_sections)?
        .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;

    // Item facts supersede the legacy/staged Stage 1 snapshot and all
    // receipts bound to its old item set. Artifact ownership is intentionally
    // left untouched here: `stage_index_and_artifacts` must first move refs for
    // removed items into the orphan ledger, then perform the full document
    // validation at the credential write boundary.
    // A resource package owns structure and script facts only. It does not get
    // a hidden fact target or inherit semantics from a legacy package section.
    document.package_semantics = project_legacy_package_semantics(document, resource_id)?;
    document.items = projection.items;
    document.index_stage = Default::default();
    Ok(roster)
}

fn project_stage1_direct_catalog_document_for_item_ids(
    document: &mut ResourceIndexDocument,
    resource_id: u64,
    expected_item_ids: Option<&BTreeSet<String>>,
) -> Result<Stage1DirectPublishedRoster, Stage1DirectPublishedRosterError> {
    let roster =
        project_stage1_direct_published_roster_for_items(document, resource_id, expected_item_ids)?
            .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    if roster.items.is_empty() {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }

    let sections_by_item_id = direct_sections_for_roster(document, resource_id, &roster)?
        .into_iter()
        .filter(|section| {
            section.data.accepted.boundary.target_kind
                == ResourceStage1PendingResourceTargetKind::Item
        })
        .map(|section| (section.data.accepted.item_id.clone(), section))
        .collect::<BTreeMap<_, _>>();
    if sections_by_item_id.len() != roster.items.len()
        || roster
            .items
            .iter()
            .any(|item| !sections_by_item_id.contains_key(&item.item_id))
    {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }

    let mut items = roster
        .items
        .iter()
        .map(|entry| {
            let record = &sections_by_item_id
                .get(&entry.item_id)
                .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?
                .data
                .accepted;
            project_catalog_item(entry, record)
        })
        .collect::<Result<Vec<_>, _>>()?;
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));

    // Item facts supersede the legacy/staged Stage 1 snapshot and all
    // receipts bound to its old item set. Artifact ownership is intentionally
    // left untouched here: `stage_index_and_artifacts` must first move refs for
    // removed items into the orphan ledger, then perform the full document
    // validation at the credential write boundary.
    // A resource package owns structure and script facts only. It does not get
    // a hidden fact target or inherit semantics from a legacy package section.
    document.package_semantics = project_legacy_package_semantics(document, resource_id)?;
    document.items = items;
    document.index_stage = Default::default();
    Ok(roster)
}

struct Stage1DirectFormalProjection {
    items: Vec<ResourceManagerResourceItem>,
    approved_sections: Vec<ResourceIndexPublishedSection>,
}

fn formal_projection(
    document: &ResourceIndexDocument,
    resource_id: u64,
    formal_items: &[ResourceManagerResourceItem],
) -> Result<Stage1DirectFormalProjection, Stage1DirectPublishedRosterError> {
    if formal_items.is_empty()
        || formal_items
            .windows(2)
            .any(|pair| pair[0].item_id >= pair[1].item_id)
    {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    for item in formal_items {
        item.validate()
            .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    }

    let expected_item_ids = formal_items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut latest_by_item = BTreeMap::new();
    for section in direct_published_sections(document, resource_id)? {
        let record = &section.data.accepted;
        if record.boundary.target_kind == ResourceStage1PendingResourceTargetKind::Item
            && expected_item_ids.contains(record.item_id.as_str())
        {
            latest_by_item.insert(record.item_id.clone(), section);
        }
    }

    let mut approved_sections = Vec::new();
    let mut items = Vec::with_capacity(formal_items.len());
    for formal_item in formal_items {
        let mut projected_item = formal_item.clone();
        if let Some(section) = latest_by_item.get(&formal_item.item_id) {
            let entry = roster_entry_from_section(section, resource_id)?;
            let approved_item = project_catalog_item(&entry, &section.data.accepted)?;
            if approved_section_matches_formal_item(formal_item, &approved_item) {
                projected_item.llm_semantics = approved_item.llm_semantics;
                approved_sections.push(section.clone());
            }
        }
        projected_item.validate().map_err(|_| {
            roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid)
        })?;
        items.push(projected_item);
    }
    Ok(Stage1DirectFormalProjection {
        items,
        approved_sections,
    })
}

fn approved_section_matches_formal_item(
    formal_item: &ResourceManagerResourceItem,
    approved_item: &ResourceManagerResourceItem,
) -> bool {
    fn boundary_ref(item: &ResourceManagerResourceItem) -> Option<&str> {
        let mut refs = item
            .source_refs
            .iter()
            .filter(|source_ref| source_ref.role == "resource_boundary")
            .map(|source_ref| source_ref.relative_ref.as_str());
        let first = refs.next();
        (refs.next().is_none()).then_some(first).flatten()
    }
    formal_item.item_id == approved_item.item_id
        && formal_item.boundary_kind == approved_item.boundary_kind
        && boundary_ref(formal_item) == boundary_ref(approved_item)
}

pub(crate) fn stage1_direct_published_section_matches_formal_item(
    section: &ResourceIndexPublishedSection,
    resource_id: u64,
    formal_item: &ResourceManagerResourceItem,
) -> Result<bool, Stage1DirectPublishedRosterError> {
    section
        .validate()
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt))?;
    if section.data.key.stage_id != RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID
        || section.data.key.resource_id != resource_id
        || section.data.accepted.boundary.target_kind
            != ResourceStage1PendingResourceTargetKind::Item
        || section.data.accepted.item_id != formal_item.item_id
    {
        return Ok(false);
    }
    let entry = roster_entry_from_section(section, resource_id)?;
    let approved_item = project_catalog_item(&entry, &section.data.accepted)?;
    Ok(approved_section_matches_formal_item(
        formal_item,
        &approved_item,
    ))
}

/// Builds the exact source-state digest stored in a direct exact-item batch.
/// It includes the full formal structure and only compatible latest approvals,
/// so adding a placeholder or approving any sibling invalidates an old plan.
pub fn project_stage1_direct_formal_projection_state(
    document: &ResourceIndexDocument,
    resource_id: u64,
    formal_items: &[ResourceManagerResourceItem],
) -> Result<Stage1DirectFormalProjectionState, Stage1DirectPublishedRosterError> {
    if document.items.is_empty() || !formal_structures_match(&document.items, formal_items) {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    let formal_items = document.items.as_slice();
    let projection = formal_projection(document, resource_id, formal_items)?;
    #[derive(Serialize)]
    struct ProjectionDigest<'a> {
        schema_id: &'static str,
        resource_id: u64,
        source_document_revision: u64,
        formal_items: &'a [ResourceManagerResourceItem],
        approved_sections: &'a [ResourceIndexPublishedSection],
    }
    let projection_sha256 = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&ProjectionDigest {
                schema_id: "yichen.resource.stage1_direct.formal_projection.v1",
                resource_id,
                source_document_revision: document.document_revision,
                formal_items,
                approved_sections: &projection.approved_sections,
            })
            .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?
        )
    );
    Ok(Stage1DirectFormalProjectionState {
        resource_id,
        source_document_revision: document.document_revision,
        formal_item_ids: formal_items
            .iter()
            .map(|item| item.item_id.clone())
            .collect(),
        approved_item_ids: projection
            .approved_sections
            .iter()
            .map(|section| section.data.accepted.item_id.clone())
            .collect(),
        projection_sha256,
    })
}

fn formal_structures_match(
    document_items: &[ResourceManagerResourceItem],
    catalog_items: &[ResourceManagerResourceItem],
) -> bool {
    document_items.len() == catalog_items.len()
        && document_items
            .iter()
            .zip(catalog_items)
            .all(|(left, right)| {
                left.item_id == right.item_id
                    && left.boundary_kind == right.boundary_kind
                    && left.containing_group == right.containing_group
                    && left.source_refs == right.source_refs
            })
}

/// Idempotent recovery may skip the YCR replace only when the compatibility
/// projection already equals the projection derived from the formal roster.
pub(crate) fn stage1_direct_catalog_projection_matches_roster(
    document: &ResourceIndexDocument,
    resource_id: u64,
    package_root: &Path,
    formal_items: &[ResourceManagerResourceItem],
) -> Result<bool, Stage1DirectPublishedRosterError> {
    let mut projected = document.clone();
    let roster = project_stage1_direct_catalog_document_for_items(
        &mut projected,
        resource_id,
        formal_items,
    )?;
    refresh_stage1_direct_catalog_technical_facts(&mut projected, &roster, package_root);
    Ok(document.package_semantics == projected.package_semantics
        && document.items == projected.items
        && document.index_stage == projected.index_stage)
}

/// Re-collects the small, suffix-selected script facts after accepted Stage 1
/// facts and classification have been projected. A missing, changed, unknown,
/// directory, virtual, or multi-source boundary never blocks publication and
/// never borrows a probe family from classification.
pub(crate) fn refresh_stage1_direct_catalog_technical_facts(
    document: &mut ResourceIndexDocument,
    roster: &Stage1DirectPublishedRoster,
    package_root: &Path,
) {
    let entries = roster
        .items
        .iter()
        .map(|entry| (entry.item_id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    for item in &mut document.items {
        let Some(entry) = entries.get(item.item_id.as_str()) else {
            continue;
        };
        let [locator] = entry.source_locators.as_slice() else {
            continue;
        };
        let kind = match locator.kind {
            ResourceBoundaryEntryKind::File => ScannedBoundaryEntryKind::File,
            ResourceBoundaryEntryKind::Directory => ScannedBoundaryEntryKind::Directory,
            ResourceBoundaryEntryKind::Virtual => continue,
        };
        let file_extension = (kind == ScannedBoundaryEntryKind::File)
            .then(|| {
                Path::new(&locator.relative_ref)
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .filter(|extension| !extension.is_empty())
                    .map(str::to_ascii_lowercase)
            })
            .flatten();
        let boundary = ResourceBoundaryItemProjection {
            source_label: catalog_source_label(entry),
            boundary_relative_path: locator.relative_ref.clone(),
            containing_group: entry.boundary.containing_group.clone(),
            metadata: ResourceBoundaryLightweightMetadata {
                kind,
                size_bytes: locator.size_bytes,
                modified_at_unix_ms: locator.modified_at_unix_ms,
                file_extension,
                immediate_entry_count: None,
            },
        };
        if let Ok(facts) = collect_resource_boundary_lightweight_technical_facts(
            package_root,
            &boundary,
            &roster.source_fence_sha256,
            entry.reviewed_at_unix_ms,
        ) {
            item.script_facts = facts;
        }
    }
}

fn direct_sections_for_roster(
    document: &ResourceIndexDocument,
    resource_id: u64,
    roster: &Stage1DirectPublishedRoster,
) -> Result<Vec<ResourceIndexPublishedSection>, Stage1DirectPublishedRosterError> {
    let expected = roster
        .items
        .iter()
        .map(|entry| (entry.item_id.as_str(), entry.record_id.as_str()))
        .collect::<BTreeMap<_, _>>();
    let mut sections = BTreeMap::new();
    for raw in &document.published_sections {
        if !is_known_published_section(raw) {
            continue;
        }
        let section = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
            .map_err(|_| {
                roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
            })?;
        section.validate().map_err(|_| {
            roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
        })?;
        if section.data.key.resource_id != resource_id {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::ResourceMismatch,
            ));
        }
        if section.data.key.stage_id == RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID
            && expected
                .get(section.data.accepted.item_id.as_str())
                .is_some_and(|record_id| *record_id == section.data.accepted.record_id)
        {
            sections.insert(section.data.accepted.item_id.clone(), section);
        }
    }
    if sections.len() != expected.len() {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    Ok(sections.into_values().collect())
}

fn project_legacy_package_semantics(
    document: &ResourceIndexDocument,
    resource_id: u64,
) -> Result<ResourceManagerPackageLlmSemantics, Stage1DirectPublishedRosterError> {
    let mut projected = None;
    for section in direct_published_sections(document, resource_id)? {
        if section.data.accepted.boundary.target_kind
            != ResourceStage1PendingResourceTargetKind::Package
        {
            continue;
        }
        let Some(field) = section
            .data
            .accepted
            .fields
            .iter()
            .find(|field| field.field_id == "legacy.resource_package")
        else {
            continue;
        };
        let semantics = field
            .value
            .as_ref()
            .and_then(|value| value.get("semantics"))
            .cloned()
            .and_then(|value| {
                serde_json::from_value::<ResourceManagerPackageLlmSemantics>(value).ok()
            })
            .ok_or_else(|| {
                roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
            })?;
        semantics.validate().map_err(|_| {
            roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
        })?;
        if projected.replace(semantics).is_some() {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::RosterInvalid,
            ));
        }
    }
    Ok(projected.unwrap_or_default())
}

fn legacy_resource_item(
    record: &ResourceStage1AcceptedReviewRecord,
) -> Result<Option<ResourceManagerResourceItem>, Stage1DirectPublishedRosterError> {
    let Some(field) = record
        .fields
        .iter()
        .find(|field| field.field_id == "legacy.resource_item")
    else {
        return Ok(None);
    };
    let original = field
        .value
        .as_ref()
        .and_then(|value| value.get("resource_item"))
        .cloned()
        .and_then(|value| serde_json::from_value::<ResourceManagerResourceItem>(value).ok())
        .ok_or_else(|| {
            roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
        })?;
    original
        .validate()
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt))?;
    let item = field
        .value
        .as_ref()
        .and_then(|value| value.get("canonical_resource_item"))
        .cloned()
        .and_then(|value| serde_json::from_value::<ResourceManagerResourceItem>(value).ok())
        .ok_or_else(|| {
            roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt)
        })?;
    item.validate()
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt))?;
    if original.item_id != item.item_id {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    Ok(Some(item))
}

fn project_catalog_item(
    entry: &Stage1DirectPublishedRosterEntry,
    record: &ResourceStage1AcceptedReviewRecord,
) -> Result<ResourceManagerResourceItem, Stage1DirectPublishedRosterError> {
    if entry.target_kind != ResourceStage1PendingResourceTargetKind::Item
        || entry.parent_item_id.is_none()
        || record.item_id != entry.item_id
    {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    }
    if let Some(mut legacy_item) = legacy_resource_item(record)? {
        if legacy_item.item_id != entry.item_id {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::RosterInvalid,
            ));
        }
        let boundary_kind = match entry.source_locators.as_slice() {
            [locator] => match locator.kind {
                ResourceBoundaryEntryKind::File => ResourceBoundaryKind::SingleFile,
                ResourceBoundaryEntryKind::Directory => ResourceBoundaryKind::Directory,
                ResourceBoundaryEntryKind::Virtual => ResourceBoundaryKind::Virtual,
            },
            _ => ResourceBoundaryKind::MultipleEntries,
        };
        let boundary_refs = legacy_item
            .source_refs
            .iter()
            .filter(|source| source.role == "resource_boundary")
            .map(|source| source.relative_ref.as_str())
            .collect::<Vec<_>>();
        let locator_refs = entry
            .source_locators
            .iter()
            .map(|locator| locator.relative_ref.as_str())
            .collect::<Vec<_>>();
        if boundary_refs != locator_refs
            || legacy_item.boundary_kind != Some(boundary_kind)
            || legacy_item.llm_semantics.category.as_deref()
                != Some(record.classification_id.as_str())
        {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::RosterInvalid,
            ));
        }
        let direct_fields = accepted_projection_fields(record)?;
        legacy_item
            .llm_semantics
            .pipeline_fields
            .retain(|field_id, _| {
                !matches!(
                    field_id.as_str(),
                    "stage1_direct.identity" | "stage1_direct.classification"
                )
            });
        legacy_item
            .llm_semantics
            .pipeline_fields
            .extend(direct_fields);
        legacy_item.knowledge_indexed = false;
        legacy_item.information_indexed = false;
        legacy_item.validate().map_err(|_| {
            roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid)
        })?;
        return Ok(legacy_item);
    }

    let source_label = catalog_source_label(entry);
    let names = accepted_name_semantics(record);
    let mut semantics = ResourceManagerItemLlmSemantics {
        names,
        name: None,
        aliases: Vec::new(),
        description: accepted_string(record, &[".description"]),
        short_summary: accepted_string(record, &[".concise_summary", ".short_summary"]),
        long_summary: accepted_string(record, &[".long_summary"]),
        category: Some(record.classification_id.clone()),
        keywords: accepted_string_list(record, &[".keywords"]),
        tags: accepted_string_list(record, &[".tags"]),
        creators: accepted_object_string_list(
            record,
            &[
                "identity.responsible_entities",
                ".responsible_entities",
                ".creators",
            ],
            "name",
        ),
        series: accepted_object_string_list(
            record,
            &["identity.parent_works", ".parent_works", ".series"],
            "object_name",
        )
        .into_iter()
        .next(),
        languages: accepted_object_string_list(
            record,
            &[
                "identity.translated_titles",
                ".translated_titles",
                ".languages",
            ],
            "language",
        ),
        pipeline_fields: accepted_projection_fields(record)?,
        ..ResourceManagerItemLlmSemantics::default()
    };
    semantics.aliases.sort();
    semantics.keywords.sort();
    semantics.tags.sort();
    semantics.creators.sort();
    semantics.languages.sort();

    let mut detected_formats = entry
        .source_locators
        .iter()
        .filter(|locator| locator.kind == ResourceBoundaryEntryKind::File)
        .filter_map(|locator| {
            Path::new(&locator.relative_ref)
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .filter(|extension| !extension.is_empty())
        })
        .collect::<Vec<_>>();
    detected_formats.sort();
    detected_formats.dedup();
    let total_size_bytes = entry
        .source_locators
        .iter()
        .filter_map(|locator| locator.size_bytes)
        .try_fold(0_u64, u64::checked_add)
        .ok_or_else(|| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    let modified_at_unix_ms = entry
        .source_locators
        .iter()
        .filter_map(|locator| locator.modified_at_unix_ms)
        .max();
    let boundary_relative_ref = catalog_boundary_relative_ref(&entry.source_locators)?;
    let boundary_kind = match entry.source_locators.as_slice() {
        [locator] => match locator.kind {
            ResourceBoundaryEntryKind::File => ResourceBoundaryKind::SingleFile,
            ResourceBoundaryEntryKind::Directory => ResourceBoundaryKind::Directory,
            ResourceBoundaryEntryKind::Virtual => ResourceBoundaryKind::Virtual,
        },
        _ => ResourceBoundaryKind::MultipleEntries,
    };
    let item = ResourceManagerResourceItem {
        item_id: entry.item_id.clone(),
        source_labels: vec![source_label],
        boundary_kind: Some(boundary_kind),
        containing_group: entry.boundary.containing_group.clone(),
        indexing_note: String::new(),
        source_refs: vec![ResourceManagerSourceRef {
            relative_ref: boundary_relative_ref,
            role: "resource_boundary".to_owned(),
        }],
        script_facts: ResourceManagerItemScriptFacts {
            total_size_bytes,
            modified_at_unix_ms,
            inspected_at_unix_ms: record.reviewed_at_unix_ms,
            detected_formats,
            facets: Vec::new(),
            completeness: ResourceManagerFactCompleteness::Partial,
            lightweight_technical: None,
        },
        llm_semantics: semantics,
        knowledge_indexed: false,
        information_indexed: false,
    };
    item.validate()
        .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid))?;
    Ok(item)
}

fn accepted_name_semantics(
    record: &ResourceStage1AcceptedReviewRecord,
) -> ResourceManagerItemNameSemantics {
    let official_original_names = accepted_string(
        record,
        &[
            "identity.original_title",
            ".original_title",
            ".official_original_names",
        ],
    )
    .into_iter()
    .collect();
    let translated_titles = accepted_object_values(
        record,
        &["identity.translated_titles", ".translated_titles"],
    );
    let mut chinese_names = Vec::new();
    let mut english_names = Vec::new();
    for title in translated_titles {
        let Some(name) = title.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let language = title
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if language.starts_with("zh") || language.contains("chinese") || language.contains('中') {
            chinese_names.push(name.to_owned());
        } else if language.starts_with("en")
            || language.contains("english")
            || language.contains('英')
        {
            english_names.push(name.to_owned());
        }
    }
    let aliases = accepted_object_string_list(
        record,
        &[
            "identity.short_or_former_titles",
            ".short_or_former_titles",
            ".aliases",
        ],
        "name",
    );
    let edition_and_version_labels = accepted_string(
        record,
        &[
            "identity.edition_or_version",
            ".edition_or_version",
            ".edition_and_version_labels",
        ],
    )
    .into_iter()
    .collect();
    ResourceManagerItemNameSemantics {
        official_original_names,
        chinese_names,
        english_names,
        aliases,
        edition_and_version_labels,
        ..ResourceManagerItemNameSemantics::default()
    }
}

fn accepted_object_values<'a>(
    record: &'a ResourceStage1AcceptedReviewRecord,
    suffixes: &[&str],
) -> Vec<&'a serde_json::Map<String, Value>> {
    accepted_value(record, suffixes)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .collect()
}

fn accepted_object_string_list(
    record: &ResourceStage1AcceptedReviewRecord,
    suffixes: &[&str],
    property: &str,
) -> Vec<String> {
    let mut values = accepted_object_values(record, suffixes)
        .into_iter()
        .filter_map(|value| value.get(property))
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if values.is_empty() {
        values = accepted_string_list(record, suffixes);
    }
    values.sort();
    values.dedup();
    values
}

fn catalog_boundary_relative_ref(
    locators: &[ResourceIndexSourceLocator],
) -> Result<String, Stage1DirectPublishedRosterError> {
    let Some(first) = locators.first() else {
        return Err(roster_error(
            Stage1DirectPublishedRosterErrorKind::RosterInvalid,
        ));
    };
    if locators.len() == 1 {
        return Ok(first.relative_ref.clone());
    }
    if locators.iter().any(|locator| locator.relative_ref == ".") {
        return Ok(".".to_owned());
    }

    let first_components = first.relative_ref.split('/').collect::<Vec<_>>();
    let common_count =
        locators
            .iter()
            .skip(1)
            .fold(first_components.len(), |common_count, locator| {
                first_components
                    .iter()
                    .take(common_count)
                    .zip(locator.relative_ref.split('/'))
                    .take_while(|(left, right)| left == &right)
                    .count()
            });
    if common_count == 0 {
        return Ok(".".to_owned());
    }
    let common = first_components[..common_count].join("/");
    if locators.iter().any(|locator| {
        locator.relative_ref == common && locator.kind != ResourceBoundaryEntryKind::Directory
    }) {
        return Ok(common
            .rsplit_once('/')
            .map_or_else(|| ".".to_owned(), |(parent, _)| parent.to_owned()));
    }
    Ok(common)
}

fn catalog_source_label(entry: &Stage1DirectPublishedRosterEntry) -> String {
    let mechanical = entry.boundary.mechanical_label.trim();
    if !mechanical.is_empty() && mechanical.len() <= 255 && !mechanical.contains(['/', '\\', '\0'])
    {
        return mechanical.to_owned();
    }
    entry
        .source_locators
        .iter()
        .filter_map(|locator| Path::new(&locator.relative_ref).file_name())
        .filter_map(|name| name.to_str())
        .find(|name| !name.is_empty() && name.len() <= 255 && !name.contains(['/', '\\', '\0']))
        .map(str::to_owned)
        .unwrap_or_else(|| entry.item_id.clone())
}

fn accepted_projection_fields(
    record: &ResourceStage1AcceptedReviewRecord,
) -> Result<BTreeMap<String, Value>, Stage1DirectPublishedRosterError> {
    let mut values = BTreeMap::from([
        ("stage1_direct.identity".to_owned(), record.identity.clone()),
        (
            "stage1_direct.classification".to_owned(),
            Value::String(record.classification_id.clone()),
        ),
    ]);
    for field in &record.fields {
        let value = serde_json::to_value(field).map_err(|_| {
            roster_error(Stage1DirectPublishedRosterErrorKind::IndexDocumentInvalid)
        })?;
        if values.insert(field.field_id.clone(), value).is_some() {
            return Err(roster_error(
                Stage1DirectPublishedRosterErrorKind::RosterInvalid,
            ));
        }
    }
    Ok(values)
}

fn accepted_string(
    record: &ResourceStage1AcceptedReviewRecord,
    suffixes: &[&str],
) -> Option<String> {
    accepted_value(record, suffixes)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn accepted_string_list(
    record: &ResourceStage1AcceptedReviewRecord,
    suffixes: &[&str],
) -> Vec<String> {
    let Some(value) = accepted_value(record, suffixes) else {
        return Vec::new();
    };
    let mut values = match value {
        Value::String(value) => vec![value.clone()],
        Value::Array(values) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    values.sort();
    values.dedup();
    values
}

fn accepted_value<'a>(
    record: &'a ResourceStage1AcceptedReviewRecord,
    suffixes: &[&str],
) -> Option<&'a Value> {
    record.fields.iter().find_map(|field| {
        (field.status == ResourceStage1AcceptedFieldStatus::Value
            && suffixes
                .iter()
                .any(|suffix| field.field_id.ends_with(suffix)))
        .then_some(field.value.as_ref())
        .flatten()
    })
}

fn roster_digest(
    roster: &Stage1DirectPublishedRoster,
) -> Result<String, Stage1DirectPublishedRosterError> {
    #[derive(Serialize)]
    struct DigestView<'a> {
        schema_id: &'static str,
        schema_version: u16,
        resource_id: u64,
        source_document_revision: u64,
        source_session_id: &'a str,
        source_generation: u64,
        source_draft_revision: u64,
        source_fence_sha256: &'a str,
        package: &'a Stage1DirectPublishedRosterEntry,
        items: &'a [Stage1DirectPublishedRosterEntry],
    }
    let bytes = serde_json::to_vec(&DigestView {
        schema_id: "yichen.resource.stage1_direct.published_roster",
        schema_version: 1,
        resource_id: roster.resource_id,
        source_document_revision: roster.source_document_revision,
        source_session_id: &roster.source_session_id,
        source_generation: roster.source_generation,
        source_draft_revision: roster.source_draft_revision,
        source_fence_sha256: &roster.source_fence_sha256,
        package: &roster.package,
        items: &roster.items,
    })
    .map_err(|_| roster_error(Stage1DirectPublishedRosterErrorKind::RosterInvalid))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn is_known_published_section(value: &Value) -> bool {
    value
        .get("schema_id")
        .and_then(Value::as_str)
        .is_some_and(|schema_id| schema_id == RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
}

const fn roster_error(
    kind: Stage1DirectPublishedRosterErrorKind,
) -> Stage1DirectPublishedRosterError {
    Stage1DirectPublishedRosterError { kind }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use serde_json::json;
    use sha2::{Digest, Sha256};
    use yichen_contracts::{
        RESOURCE_CREDENTIAL_SCHEMA_ID, RESOURCE_CREDENTIAL_SCHEMA_VERSION,
        RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION, RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
        RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION, RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID,
        RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION, RESOURCE_MANIFEST_FILE,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION, ResourceBoundaryEntry,
        ResourceBoundaryEntryKind, ResourceBoundaryKind, ResourceBoundaryManifest,
        ResourceCredential, ResourceIndexArtifactAvailability, ResourceIndexArtifactKind,
        ResourceIndexArtifactOrigin, ResourceIndexArtifactRef, ResourceIndexDocumentProvenance,
        ResourceIndexPublishedDataRecord, ResourceIndexPublishedFieldIndex,
        ResourceIndexPublishedIndexRecord, ResourceIndexPublishedRecordKey,
        ResourceIndexSchemaManifest, ResourceIndexSourceSnapshot, ResourceManagerFactCompleteness,
        ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
        ResourceStage1AcceptedField, ResourceStage1AcceptedFieldStatus,
        ResourceStage1AcceptedReviewRecord, ResourceStage1BoundaryState,
        ResourceStage1PendingResourceVersionState, resource_index_classification_catalog_sha256,
        resource_index_field_catalog_sha256, resource_index_published_data_digest,
        resource_index_published_field_sha256, resource_index_published_index_digest,
        resource_index_schema_manifest_sha256, resource_index_stable_field_key,
        resource_stage1_accepted_canonical_content_sha256,
    };

    use super::*;
    use crate::stage1_direct::test_fixtures;

    fn digest(byte: u8) -> String {
        format!("{:x}", Sha256::digest([byte]))
    }

    fn pending_resource_sha256(value: &ResourceStage1PendingResource) -> String {
        let mut hashable = value.clone();
        hashable.row_sha256.clear();
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&hashable).expect("boundary serializes"))
        )
    }

    fn boundary(
        session_id: &str,
        item_id: &str,
        target_kind: ResourceStage1PendingResourceTargetKind,
        parent_item_id: Option<&str>,
        label: &str,
    ) -> ResourceStage1PendingResource {
        let mut value = ResourceStage1PendingResource {
            session_id: session_id.to_owned(),
            generation: 1,
            candidate_id: item_id.to_owned(),
            draft_revision: 1,
            version_state: ResourceStage1PendingResourceVersionState::Confirmed,
            target_kind,
            parent_candidate_id: parent_item_id.map(str::to_owned),
            mechanical_label: label.to_owned(),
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
            source_fence_sha256: digest(b'f'),
            schema_id: "resource.stage1.pending".to_owned(),
            schema_version: 1,
            writer_run_id: format!("run_{session_id}"),
            writer_revision: 1,
            row_sha256: String::new(),
        };
        value.row_sha256 = pending_resource_sha256(&value);
        value.validate().expect("boundary fixture validates");
        value
    }

    fn manifest() -> ResourceIndexSchemaManifest {
        let fixture = test_fixtures::session(yichen_contracts::ResourceStage1SessionStage::Review);
        let mut value = ResourceIndexSchemaManifest {
            schema_manifest_sha256: String::new(),
            stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
            schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
            schema_version: u64::from(RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION),
            field_definitions: vec![fixture.field_catalog[0].clone()],
            classification_definitions: vec![
                fixture
                    .classification_definitions
                    .into_iter()
                    .next()
                    .expect("classification fixture"),
            ],
            created_at_unix_ms: 1,
        };
        value.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&value).expect("manifest hashes");
        value.validate().expect("manifest validates");
        value
    }

    fn section(
        session_id: &str,
        item_id: &str,
        target_kind: ResourceStage1PendingResourceTargetKind,
        parent_item_id: Option<&str>,
        record_suffix: &str,
        locator: &str,
    ) -> ResourceIndexPublishedSection {
        let manifest = manifest();
        let accepted_field = ResourceStage1AcceptedField {
            field_id: manifest.field_definitions[0].field_id.clone(),
            status: ResourceStage1AcceptedFieldStatus::NotAvailable,
            value: None,
            provenance: Vec::new(),
            human_decision_ref: None,
        };
        let boundary = boundary(session_id, item_id, target_kind, parent_item_id, item_id);
        let mut accepted = ResourceStage1AcceptedReviewRecord {
            record_id: format!("record_{record_suffix}"),
            session_id: session_id.to_owned(),
            generation: 1,
            resource_id: 1,
            item_id: item_id.to_owned(),
            stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
            publication_revision: 1,
            source_draft_revision: 1,
            expected_source_revision: 1,
            source_fence_sha256: digest(b'f'),
            automatic_payload_sha256: digest(b'a'),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
            canonical_content_sha256: String::new(),
            boundary,
            identity: json!({"stable_id": item_id}),
            identity_provenance: Vec::new(),
            identity_human_decision_ref: None,
            classification_id: manifest.classification_definitions[0]
                .classification_id
                .clone(),
            classification_provenance: Vec::new(),
            classification_human_decision_ref: None,
            fields: vec![accepted_field.clone()],
            reviewed_at_unix_ms: 10,
        };
        accepted.canonical_content_sha256 =
            resource_stage1_accepted_canonical_content_sha256(&accepted)
                .expect("accepted record hashes");
        accepted.validate().expect("accepted record validates");

        let key = ResourceIndexPublishedRecordKey {
            record_id: accepted.record_id.clone(),
            resource_id: 1,
            item_id: item_id.to_owned(),
            stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
            schema_id: manifest.schema_id.clone(),
            schema_version: manifest.schema_version,
            publication_revision: 1,
            source_digest: accepted.source_fence_sha256.clone(),
            canonical_content_sha256: accepted.canonical_content_sha256.clone(),
            field_catalog_sha256: resource_index_field_catalog_sha256(&manifest)
                .expect("field catalog hashes"),
            classification_catalog_sha256: resource_index_classification_catalog_sha256(&manifest)
                .expect("classification catalog hashes"),
            schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
        };
        let source_locators = vec![ResourceIndexSourceLocator {
            relative_ref: locator.to_owned(),
            kind: if locator == "." {
                ResourceBoundaryEntryKind::Directory
            } else {
                ResourceBoundaryEntryKind::File
            },
            size_bytes: (locator != ".").then_some(1),
            modified_at_unix_ms: None,
        }];
        let mut data = ResourceIndexPublishedDataRecord {
            key: key.clone(),
            data_revision: 1,
            accepted: accepted.clone(),
            representative_image_ref: None,
            source_locators,
            data_digest: String::new(),
        };
        data.data_digest = resource_index_published_data_digest(&data).expect("data hashes");
        let indexed_field = ResourceIndexPublishedFieldIndex {
            stable_field_key: resource_index_stable_field_key(
                &key.stage_id,
                &key.schema_id,
                &accepted_field.field_id,
            ),
            field_id: accepted_field.field_id.clone(),
            projection: manifest.field_definitions[0].index_projection,
            data_field_sha256: resource_index_published_field_sha256(&accepted_field)
                .expect("field hashes"),
            searchable_value: None,
        };
        let mut index = ResourceIndexPublishedIndexRecord {
            key,
            index_revision: 1,
            data_digest: data.data_digest.clone(),
            identity: accepted.identity,
            classification_id: accepted.classification_id,
            fields: vec![indexed_field],
            index_digest: String::new(),
        };
        index.index_digest = resource_index_published_index_digest(&index).expect("index hashes");
        let value = ResourceIndexPublishedSection {
            schema_id: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION,
            manifest,
            data,
            index,
        };
        value.validate().expect("section validates");
        value
    }

    struct FixtureSource<'a> {
        root: &'a Path,
        locator: &'a str,
        kind: ResourceBoundaryEntryKind,
    }

    fn section_for_source(
        session_id: &str,
        item_id: &str,
        target_kind: ResourceStage1PendingResourceTargetKind,
        parent_item_id: Option<&str>,
        record_suffix: &str,
        source: FixtureSource<'_>,
    ) -> ResourceIndexPublishedSection {
        let mut value = section(
            session_id,
            item_id,
            target_kind,
            parent_item_id,
            record_suffix,
            source.locator,
        );
        let metadata =
            fs::metadata(source.root.join(source.locator)).expect("fixture source metadata");
        value.data.source_locators = vec![ResourceIndexSourceLocator {
            relative_ref: source.locator.to_owned(),
            kind: source.kind,
            size_bytes: (source.kind == ResourceBoundaryEntryKind::File).then_some(metadata.len()),
            modified_at_unix_ms: None,
        }];
        value.data.data_digest =
            resource_index_published_data_digest(&value.data).expect("data rehashes");
        value.index.data_digest = value.data.data_digest.clone();
        value.index.index_digest =
            resource_index_published_index_digest(&value.index).expect("index rehashes");
        value.validate().expect("source section validates");
        value
    }

    fn fixture_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "yichen-stage1-direct-roster-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn atom(kind: &[u8; 4], payload: Vec<u8>) -> Vec<u8> {
        let mut value = Vec::new();
        value.extend_from_slice(
            &u32::try_from(payload.len() + 8)
                .expect("synthetic atom length")
                .to_be_bytes(),
        );
        value.extend_from_slice(kind);
        value.extend_from_slice(&payload);
        value
    }

    fn synthetic_mp4() -> Vec<u8> {
        let mut mvhd = vec![0_u8; 20];
        mvhd[12..16].copy_from_slice(&1_000_u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&5_000_u32.to_be_bytes());
        let mut tkhd = vec![0_u8; 84];
        tkhd[76..80].copy_from_slice(&(1_280_u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(720_u32 << 16).to_be_bytes());
        let mut mdhd = vec![0_u8; 20];
        mdhd[12..16].copy_from_slice(&1_000_u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&5_000_u32.to_be_bytes());
        let mut hdlr = vec![0_u8; 12];
        hdlr[8..12].copy_from_slice(b"vide");
        let mut stsd = vec![0_u8; 16];
        stsd[7] = 1;
        stsd[8..12].copy_from_slice(&16_u32.to_be_bytes());
        stsd[12..16].copy_from_slice(b"avc1");
        let mdia = atom(
            b"mdia",
            [
                atom(b"mdhd", mdhd),
                atom(b"hdlr", hdlr),
                atom(b"minf", atom(b"stbl", atom(b"stsd", stsd))),
            ]
            .concat(),
        );
        let moov = atom(
            b"moov",
            [
                atom(b"mvhd", mvhd),
                atom(b"trak", [atom(b"tkhd", tkhd), mdia].concat()),
            ]
            .concat(),
        );
        [atom(b"ftyp", b"isom\0\0\0\x01".to_vec()), moov].concat()
    }

    fn document(sections: Vec<Value>) -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 3,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(1),
                total_size_bytes: Some(2),
                captured_at_unix_ms: 1,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(1),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(2),
                observed_at_unix_ms: 1,
                extractor_id: "fixture.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: sections,
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "run_fixture".to_owned(),
                pipeline_id: "fixture.pipeline".to_owned(),
                pipeline_version: 1,
                script_producers: Vec::new(),
                semantic_producers: vec!["fixture.publisher".to_owned()],
                committed_at_unix_ms: 1,
            },
        }
    }

    #[test]
    fn publication_refreshes_suffix_facts_and_does_not_guess_unknown_or_directory_facets() {
        let root = fixture_root("suffix-publication");
        fs::create_dir_all(root.join("collection")).expect("fixture directory");

        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1_920_u32.to_be_bytes());
        png.extend_from_slice(&1_080_u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        fs::write(root.join("cover.png"), png).expect("png fixture");

        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&36_u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&44_100_u32.to_le_bytes());
        wav.extend_from_slice(&176_400_u32.to_le_bytes());
        wav.extend_from_slice(&4_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&0_u32.to_le_bytes());
        fs::write(root.join("voice.wav"), wav).expect("wav fixture");
        fs::write(root.join("episode.mp4"), synthetic_mp4()).expect("mp4 fixture");
        fs::write(root.join("archive.iso"), b"unknown technical format").expect("unknown fixture");

        let package = section(
            "session_suffix",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "package",
            ".",
        );
        let mut sections = vec![raw(package)];
        for (item_id, locator, kind) in [
            ("image-item", "cover.png", ResourceBoundaryEntryKind::File),
            ("audio-item", "voice.wav", ResourceBoundaryEntryKind::File),
            ("video-item", "episode.mp4", ResourceBoundaryEntryKind::File),
            (
                "unknown-item",
                "archive.iso",
                ResourceBoundaryEntryKind::File,
            ),
            (
                "directory-item",
                "collection",
                ResourceBoundaryEntryKind::Directory,
            ),
        ] {
            sections.push(raw(section_for_source(
                "session_suffix",
                item_id,
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                item_id,
                FixtureSource {
                    root: &root,
                    locator,
                    kind,
                },
            )));
        }
        let mut document = document(sections);
        let roster = project_stage1_direct_catalog_document(&mut document, 1)
            .expect("formal roster projects");
        refresh_stage1_direct_catalog_technical_facts(&mut document, &roster, &root);

        for (item_id, expected_kind) in [
            ("image-item", "image"),
            ("audio-item", "audio"),
            ("video-item", "video"),
        ] {
            let item = document
                .items
                .iter()
                .find(|item| item.item_id == item_id)
                .expect("published item");
            assert_eq!(item.script_facts.facets.len(), 1);
            assert_eq!(
                serde_json::to_value(&item.script_facts.facets[0])
                    .expect("facet serializes")
                    .get("kind")
                    .and_then(Value::as_str),
                Some(expected_kind)
            );
        }
        for item_id in ["unknown-item", "directory-item"] {
            let item = document
                .items
                .iter()
                .find(|item| item.item_id == item_id)
                .expect("published item");
            assert!(item.script_facts.facets.is_empty());
        }
        assert!(
            stage1_direct_catalog_projection_matches_roster(&document, 1, &root, &document.items)
                .expect("suffix-enriched projection remains idempotent")
        );
        let _ = fs::remove_dir_all(root);
    }

    fn credential_package() -> crate::ResourceCredentialPackage {
        crate::ResourceCredentialPackage {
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
                entries: vec![ResourceBoundaryEntry {
                    relative_ref: ".".to_owned(),
                    kind: ResourceBoundaryEntryKind::Directory,
                    media_type: None,
                    size_bytes: None,
                    modified_at_unix_ms: Some(1),
                }],
                include_rules: Vec::new(),
                exclude_rules: Vec::new(),
                associated_files: Vec::new(),
            },
            extension_metadata: BTreeMap::new(),
        }
    }

    fn legacy_stage_for(
        document: &ResourceIndexDocument,
    ) -> yichen_contracts::ResourceIndexStageState {
        let legacy = json!({
            "schema_id": RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
            "schema_version": RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION,
            "document_revision": document.document_revision,
            "source_snapshot": &document.source_snapshot,
            "package_script_facts": &document.package_script_facts,
            "package_semantics": &document.package_semantics,
            "items": &document.items,
            "artifact_refs": &document.artifact_refs,
            "provenance": &document.provenance,
        });
        crate::decode_resource_index_document(
            &serde_json::to_vec(&legacy).expect("legacy fixture serializes"),
        )
        .expect("legacy fixture migrates")
        .index_stage
    }

    fn old_item_artifact(item_id: &str) -> ResourceIndexArtifactRef {
        let reference = ResourceIndexArtifactRef {
            artifact_id: "old_item_review".to_owned(),
            item_id: Some(item_id.to_owned()),
            field_id: "item.review".to_owned(),
            kind: ResourceIndexArtifactKind::LongFormText,
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: "Review".to_owned(),
            lead: "A retained item review.".to_owned(),
            summary: "This review remains attached to the old stable item ID.".to_owned(),
            source_urls: Vec::new(),
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        };
        reference.validate().expect("artifact fixture validates");
        reference
    }

    fn raw(section: ResourceIndexPublishedSection) -> Value {
        serde_json::to_value(section).expect("section serializes")
    }

    #[test]
    fn stage1_published_record_reserves_an_empty_representative_image_slot() {
        let section = section(
            "session_image_slot",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "image_slot",
            ".",
        );
        assert_eq!(section.data.representative_image_ref, None);

        let original_digest = section.data.data_digest.clone();
        let mut serialized = serde_json::to_value(&section.data).expect("data serializes");
        assert!(serialized["representative_image_ref"].is_null());
        serialized
            .as_object_mut()
            .expect("published data object")
            .remove("representative_image_ref");
        let legacy = serde_json::from_value::<ResourceIndexPublishedDataRecord>(serialized)
            .expect("legacy data without the image slot remains readable");
        assert_eq!(legacy.representative_image_ref, None);
        legacy.validate().expect("legacy digest remains valid");

        let mut populated = legacy;
        populated.representative_image_ref = Some("resource-cover:fixture".to_owned());
        populated.data_digest =
            resource_index_published_data_digest(&populated).expect("populated slot hashes");
        populated
            .validate()
            .expect("bounded host reference validates");
        assert_ne!(populated.data_digest, original_digest);
    }

    #[test]
    fn latest_atomic_direct_session_owns_the_roster() {
        let old_package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let old_item = section(
            "session_old",
            "1",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "old_item",
            "old.wav",
        );
        let new_package = section(
            "session_new",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "new_package",
            ".",
        );
        let new_item = section(
            "session_new",
            "2",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "new_item",
            "new.wav",
        );
        let document = document(vec![
            raw(old_package),
            raw(old_item),
            json!({"schema_id": "future.section", "schema_version": 1}),
            raw(new_package),
            raw(new_item),
        ]);

        let roster = project_stage1_direct_published_roster(&document, 1)
            .expect("roster projects")
            .expect("direct roster exists");
        assert_eq!(roster.source_session_id, "session_new");
        assert_eq!(roster.package.item_id, "package-1");
        assert_eq!(
            roster
                .items
                .iter()
                .map(|entry| entry.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["2"]
        );
        assert_eq!(roster.roster_sha256.len(), 64);
        assert_eq!(roster.items[0].canonical_content_sha256.len(), 64);
        let mut evidence_only_change = roster.clone();
        evidence_only_change.items[0].canonical_content_sha256 = digest(b'z');
        assert_eq!(
            roster_digest(&evidence_only_change).expect("roster digest"),
            roster.roster_sha256,
            "adding receipt evidence must not rotate the established roster identity",
        );
    }

    #[test]
    fn complete_package_and_items_replace_the_catalog_projection_in_stable_order() {
        let package = section(
            "session_complete",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "package",
            ".",
        );
        let item_b = section(
            "session_complete",
            "b-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_b",
            "b.pdf",
        );
        let item_a = section(
            "session_complete",
            "a-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_a",
            "a.epub",
        );
        let mut document = document(vec![raw(item_b), raw(package), raw(item_a)]);

        assert!(
            !stage1_direct_catalog_projection_matches_roster(&document, 1, Path::new("."), &[],)
                .expect("formal sections expose a repairable empty legacy projection")
        );

        let roster = project_stage1_direct_catalog_document_for_items(&mut document, 1, &[])
            .expect("an empty formal roster derives the approved structure atomically");

        assert_eq!(roster.package.item_id, "package-1");
        assert!(
            roster
                .items
                .iter()
                .all(|item| item.parent_item_id.as_deref() == Some("package-1"))
        );
        assert_eq!(
            document
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["a-item", "b-item"]
        );
        assert_eq!(document.items[0].source_labels, vec!["a-item"]);
        assert_eq!(
            document.items[0].source_refs,
            vec![ResourceManagerSourceRef {
                relative_ref: "a.epub".to_owned(),
                role: "resource_boundary".to_owned(),
            }]
        );
        assert_eq!(
            document.items[0].script_facts.detected_formats,
            vec!["epub"]
        );
        assert_eq!(document.items[1].script_facts.detected_formats, vec!["pdf"]);
        assert_eq!(
            document.package_semantics,
            ResourceManagerPackageLlmSemantics::default(),
            "the structure container must not acquire LLM package facts"
        );
        assert!(
            stage1_direct_catalog_projection_matches_roster(
                &document,
                1,
                Path::new("."),
                &document.items,
            )
            .expect("projected document remains idempotent")
        );
    }

    #[test]
    fn multiple_formal_locators_project_one_enclosing_resource_boundary_ref() {
        let file = |relative_ref: &str| ResourceIndexSourceLocator {
            relative_ref: relative_ref.to_owned(),
            kind: ResourceBoundaryEntryKind::File,
            size_bytes: Some(1),
            modified_at_unix_ms: Some(1),
        };
        assert_eq!(
            catalog_boundary_relative_ref(&[
                file("Books/Novel/book.epub"),
                file("Books/Novel/cover.jpg"),
            ])
            .expect("sibling locators have one portable enclosing boundary"),
            "Books/Novel"
        );
        assert_eq!(
            catalog_boundary_relative_ref(&[
                ResourceIndexSourceLocator {
                    relative_ref: ".".to_owned(),
                    kind: ResourceBoundaryEntryKind::Directory,
                    size_bytes: None,
                    modified_at_unix_ms: Some(1),
                },
                file("Books/Novel/book.epub"),
            ])
            .expect("the package root remains the enclosing boundary"),
            "."
        );
    }

    #[test]
    fn reindex_atomically_replaces_old_catalog_items_with_the_latest_roster() {
        let old_package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let old_item = section(
            "session_old",
            "old-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "old_item",
            "old.pdf",
        );
        let mut document = document(vec![raw(old_package), raw(old_item)]);
        project_stage1_direct_catalog_document(&mut document, 1).expect("old roster projects");
        assert_eq!(document.items[0].item_id, "old-item");

        let new_item_b = section(
            "session_new",
            "new-b",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "new_b",
            "new-b.pdf",
        );
        let new_package = section(
            "session_new",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "new_package",
            ".",
        );
        let new_item_a = section(
            "session_new",
            "new-a",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "new_a",
            "new-a.epub",
        );
        document
            .published_sections
            .extend([raw(new_item_b), raw(new_package), raw(new_item_a)]);
        document.items.clear();

        project_stage1_direct_catalog_document(&mut document, 1)
            .expect("latest complete roster replaces old projection");

        assert_eq!(
            document
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["new-a", "new-b"]
        );
        assert!(document.items.iter().all(|item| item.item_id != "old-item"));
    }

    #[test]
    fn new_direct_roster_clears_old_fact_snapshot_and_downstream_receipts() {
        let old_package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let old_item = section(
            "session_old",
            "old-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "old_item",
            "old.pdf",
        );
        let mut document = document(vec![raw(old_package), raw(old_item)]);
        project_stage1_direct_catalog_document(&mut document, 1).expect("old roster projects");
        document.index_stage = legacy_stage_for(&document);
        document
            .validate()
            .expect("old staged snapshot is internally valid");
        assert_eq!(
            document
                .index_stage
                .fact_snapshot
                .as_ref()
                .expect("old fact snapshot")
                .item_ids,
            vec!["old-item"]
        );
        assert!(document.index_stage.receipts.facts.is_some());

        let new_package = section(
            "session_new",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "new_package",
            ".",
        );
        let new_item = section(
            "session_new",
            "new-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "new_item",
            "new.epub",
        );
        let mut formal = self::document(vec![raw(new_package.clone()), raw(new_item.clone())]);
        project_stage1_direct_catalog_document(&mut formal, 1)
            .expect("new formal structure projects");
        document
            .published_sections
            .extend([raw(new_package), raw(new_item)]);

        project_stage1_direct_catalog_document_for_items(&mut document, 1, &formal.items)
            .expect("new direct roster supersedes the old staged snapshot");

        assert_eq!(document.items[0].item_id, "new-item");
        assert_eq!(document.index_stage, Default::default());
        document
            .validate()
            .expect("new roster no longer carries receipts for removed items");
    }

    #[test]
    fn removed_item_artifact_is_orphaned_after_roster_projection_before_final_validation() {
        let old_package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let old_item = section(
            "session_old",
            "old-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "old_item",
            "old.pdf",
        );
        let mut existing = document(vec![raw(old_package), raw(old_item)]);
        project_stage1_direct_catalog_document(&mut existing, 1).expect("old roster projects");
        existing.artifact_refs = vec![old_item_artifact("old-item")];
        existing.validate().expect("old item artifact is live");

        let new_package = section(
            "session_new",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "new_package",
            ".",
        );
        let new_item = section(
            "session_new",
            "new-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "new_item",
            "new.epub",
        );
        let mut formal = document(vec![raw(new_package.clone()), raw(new_item.clone())]);
        project_stage1_direct_catalog_document(&mut formal, 1)
            .expect("new formal structure projects");
        let mut next = existing.clone();
        next.published_sections
            .extend([raw(new_package), raw(new_item)]);
        project_stage1_direct_catalog_document_for_items(&mut next, 1, &formal.items)
            .expect("roster projection must not pre-validate stale artifact ownership");
        assert!(next.validate().is_err());

        let mut package = credential_package();
        crate::temporary_index_commit::stage_index_and_artifacts(
            &mut package,
            &mut next,
            Some(&existing),
            &[],
            &crate::temporary_index_commit::ResourceIndexArtifactCommitPolicy::Preserve,
        )
        .expect("artifact owner tombstones the removed item ref before final validation");

        assert!(next.artifact_refs.is_empty());
        assert_eq!(next.orphaned_artifacts.len(), 1);
        assert_eq!(
            next.orphaned_artifacts[0].reference.item_id.as_deref(),
            Some("old-item")
        );
        next.validate()
            .expect("artifact staging restores whole-document validity");
    }

    #[test]
    fn package_only_is_incomplete_but_item_facts_derive_the_structure_container() {
        let old_package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let old_item = section(
            "session_old",
            "old-item",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "old_item",
            "old.pdf",
        );
        let package_only = section(
            "session_package_only",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "package_only",
            ".",
        );
        let mut package_only_document =
            document(vec![raw(old_package), raw(old_item), raw(package_only)]);
        let original = package_only_document.clone();
        let error = project_stage1_direct_catalog_document(&mut package_only_document, 1)
            .expect_err("a package without current-session items is incomplete");
        assert_eq!(
            error.kind(),
            Stage1DirectPublishedRosterErrorKind::RosterInvalid
        );
        assert_eq!(package_only_document, original);

        let item_only = section(
            "session_item_only",
            "item-only",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_only",
            "item-only.pdf",
        );
        let mut item_only_document = document(vec![raw(item_only)]);
        let roster = project_stage1_direct_catalog_document(&mut item_only_document, 1)
            .expect("item facts complete without a package fact row");
        assert_eq!(roster.package.item_id, "package-1");
        assert_eq!(roster.items.len(), 1);
        assert_eq!(item_only_document.items[0].item_id, "item-only");
        assert_eq!(
            item_only_document.package_semantics,
            ResourceManagerPackageLlmSemantics::default()
        );
    }

    #[test]
    fn latest_item_only_publication_is_the_complete_fact_roster() {
        let old_package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let partial_item = section(
            "session_partial",
            "2",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "partial_item",
            "partial.wav",
        );
        let roster = project_stage1_direct_published_roster(
            &document(vec![raw(old_package), raw(partial_item)]),
            1,
        )
        .expect("item-only session is the complete fact publication")
        .expect("published item roster");
        assert_eq!(roster.source_session_id, "session_partial");
        assert_eq!(roster.package.item_id, "package-1");
        assert_eq!(roster.items.len(), 1);
    }

    #[test]
    fn current_structure_aggregates_item_facts_across_publication_sessions() {
        let mut structure = document(vec![
            raw(section(
                "session_structure",
                "item-a",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                "structure_a",
                "a.pdf",
            )),
            raw(section(
                "session_structure",
                "item-b",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                "structure_b",
                "b.epub",
            )),
        ]);
        project_stage1_direct_catalog_document(&mut structure, 1)
            .expect("formal structure fixture projects");

        let mut document = document(vec![
            raw(section(
                "session_item_a",
                "item-a",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                "current_a",
                "a.pdf",
            )),
            raw(section(
                "session_item_b",
                "item-b",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                "current_b",
                "b.epub",
            )),
        ]);
        document.items = structure.items;

        let roster = project_stage1_direct_catalog_document(&mut document, 1)
            .expect("current structure aggregates cross-session item facts");

        assert_eq!(roster.items.len(), 2);
        assert_eq!(
            roster
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["item-a", "item-b"]
        );
        assert_eq!(document.items.len(), 2);
        assert!(document.items.iter().all(|item| {
            item.llm_semantics.category.is_some()
                && item
                    .llm_semantics
                    .pipeline_fields
                    .contains_key("stage1_direct.classification")
        }));
    }

    #[test]
    fn exact_item_publication_preserves_approved_siblings_and_unindexed_placeholders() {
        let item_a_section = section(
            "session_item_a",
            "item-a",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_a",
            "a.pdf",
        );
        let mut approved_a_document = document(vec![raw(item_a_section.clone())]);
        project_stage1_direct_catalog_document(&mut approved_a_document, 1)
            .expect("approved sibling projects");
        let approved_a = approved_a_document.items[0].clone();

        let placeholder = |item_id: &str, relative_ref: &str| {
            let mut item = approved_a.clone();
            item.item_id = item_id.to_owned();
            item.source_labels = vec![relative_ref.to_owned()];
            item.source_refs = vec![ResourceManagerSourceRef {
                relative_ref: relative_ref.to_owned(),
                role: "resource_boundary".to_owned(),
            }];
            item.llm_semantics = ResourceManagerItemLlmSemantics::default();
            item
        };
        let placeholder_b = placeholder("item-b", "b.epub");
        let placeholder_c = placeholder("item-c", "c.pdf");
        let formal_items = vec![
            approved_a.clone(),
            placeholder_b.clone(),
            placeholder_c.clone(),
        ];
        let mut document = document(vec![raw(item_a_section)]);
        document.items = formal_items.clone();
        let before = project_stage1_direct_formal_projection_state(&document, 1, &formal_items)
            .expect("partial formal state projects");
        assert_eq!(before.approved_item_ids, ["item-a"]);
        let approved_sibling_section_before = document.published_sections[0].clone();

        document.published_sections.push(raw(section(
            "session_item_b",
            "item-b",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_b",
            "b.epub",
        )));
        let roster =
            project_stage1_direct_catalog_document_for_items(&mut document, 1, &formal_items)
                .expect("one new item can be approved without rebuilding its siblings");

        assert_eq!(
            roster
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["item-a", "item-b"]
        );
        assert_eq!(document.items[0], approved_a);
        assert_eq!(document.items[2], placeholder_c);
        assert_eq!(document.items[1].item_id, placeholder_b.item_id);
        assert_eq!(document.items[1].source_refs, placeholder_b.source_refs);
        assert!(document.items[1].llm_semantics.category.is_some());
        assert_eq!(
            document.published_sections[0], approved_sibling_section_before,
            "an exact-item publication must not rewrite an approved sibling section"
        );

        let after = project_stage1_direct_formal_projection_state(&document, 1, &formal_items)
            .expect("updated partial formal state projects");
        assert_eq!(after.approved_item_ids, ["item-a", "item-b"]);
        assert_ne!(after.projection_sha256, before.projection_sha256);
    }

    #[test]
    fn structure_replacement_preserves_only_compatible_direct_item_approvals() {
        let package_section = section(
            "session_initial",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "package_initial",
            ".",
        );
        let item_a_section = section(
            "session_initial",
            "item-a",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_a_initial",
            "a.epub",
        );
        let item_b_section = section(
            "session_initial",
            "item-b",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_b_initial",
            "b.pdf",
        );
        let future_section = json!({
            "schema_id": "future.external.section",
            "schema_version": 1,
            "payload": {"owner": "external-index"}
        });
        let mut document = document(vec![
            raw(package_section.clone()),
            raw(item_a_section.clone()),
            raw(item_b_section),
            future_section.clone(),
        ]);
        project_stage1_direct_catalog_document(&mut document, 1)
            .expect("initial A+B approvals project");
        let approved_a = document
            .items
            .iter()
            .find(|item| item.item_id == "item-a")
            .expect("approved A")
            .clone();
        let approved_a_semantics = approved_a.llm_semantics.clone();

        let mut placeholder_c = approved_a.clone();
        placeholder_c.item_id = "item-c".to_owned();
        placeholder_c.source_labels = vec!["c.pdf".to_owned()];
        placeholder_c.source_refs = vec![ResourceManagerSourceRef {
            relative_ref: "c.pdf".to_owned(),
            role: "resource_boundary".to_owned(),
        }];
        placeholder_c.llm_semantics = ResourceManagerItemLlmSemantics::default();
        let formal_items = vec![approved_a.clone(), placeholder_c.clone()];
        document.published_sections =
            crate::stage1_structure_commit::retain_compatible_stage1_direct_sections(
                std::mem::take(&mut document.published_sections),
                1,
                &formal_items,
            )
            .expect("A+B to A+C structure replacement");
        document.items = formal_items.clone();

        let retained_direct = direct_published_sections(&document, 1)
            .expect("retained direct sections remain readable");
        assert_eq!(retained_direct.len(), 2);
        assert!(retained_direct.contains(&package_section));
        assert!(retained_direct.contains(&item_a_section));
        assert!(document.published_sections.contains(&future_section));
        assert_eq!(document.items[0].llm_semantics, approved_a_semantics);
        assert_eq!(document.items[1], placeholder_c);
        let after_structure =
            project_stage1_direct_formal_projection_state(&document, 1, &formal_items)
                .expect("replacement formal state projects");
        assert_eq!(after_structure.approved_item_ids, ["item-a"]);

        document.published_sections.push(raw(section(
            "session_item_c",
            "item-c",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_c",
            "c.pdf",
        )));
        let roster =
            project_stage1_direct_catalog_document_for_items(&mut document, 1, &formal_items)
                .expect("exact C rerun keeps retained A approval");
        assert_eq!(
            roster
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["item-a", "item-c"]
        );
        assert_eq!(document.items[0], approved_a);
        assert_eq!(
            direct_published_sections(&document, 1)
                .expect("A and C sections remain readable")
                .iter()
                .map(|section| section.data.accepted.item_id.as_str())
                .collect::<Vec<_>>(),
            vec!["package-1", "item-a", "item-c"]
        );
    }

    #[test]
    fn stale_approval_for_a_different_formal_boundary_remains_a_placeholder() {
        let mut approved_a_document = document(vec![raw(section(
            "session_item_a",
            "item-a",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "item_a",
            "a.pdf",
        ))]);
        project_stage1_direct_catalog_document(&mut approved_a_document, 1)
            .expect("approved fixture projects");
        let approved_a = approved_a_document.items[0].clone();
        let mut placeholder_b = approved_a.clone();
        placeholder_b.item_id = "item-b".to_owned();
        placeholder_b.source_labels = vec!["new-b.pdf".to_owned()];
        placeholder_b.source_refs = vec![ResourceManagerSourceRef {
            relative_ref: "new-b.pdf".to_owned(),
            role: "resource_boundary".to_owned(),
        }];
        placeholder_b.llm_semantics = ResourceManagerItemLlmSemantics::default();
        let formal_items = vec![approved_a, placeholder_b.clone()];
        let mut document = document(vec![
            raw(section(
                "session_item_a",
                "item-a",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                "item_a",
                "a.pdf",
            )),
            raw(section(
                "session_stale_b",
                "item-b",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("package-1"),
                "stale_b",
                "old-b.pdf",
            )),
        ]);
        document.items = formal_items.clone();

        let state = project_stage1_direct_formal_projection_state(&document, 1, &formal_items)
            .expect("formal state ignores stale approval");
        assert_eq!(state.approved_item_ids, ["item-a"]);
        project_stage1_direct_catalog_document_for_items(&mut document, 1, &formal_items)
            .expect("compatible sibling keeps the partial projection valid");
        assert_eq!(document.items[1], placeholder_b);
    }

    #[test]
    fn formal_projection_fence_exists_before_any_item_is_approved() {
        let mut fixture = document(Vec::new());
        let placeholder = ResourceManagerResourceItem {
            item_id: "item-new".to_owned(),
            source_labels: vec!["new.pdf".to_owned()],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: "new.pdf".to_owned(),
                role: "resource_boundary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: None,
                inspected_at_unix_ms: 1,
                detected_formats: vec!["pdf".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        };
        placeholder.validate().expect("placeholder validates");
        fixture.items = vec![placeholder.clone()];

        let state = project_stage1_direct_formal_projection_state(&fixture, 1, &[placeholder])
            .expect("an all-placeholder structure still has a CAS fence");
        assert_eq!(state.formal_item_ids, ["item-new"]);
        assert!(state.approved_item_ids.is_empty());
        assert_eq!(state.projection_sha256.len(), 64);

        let mut detached_catalog_item = fixture.items[0].clone();
        detached_catalog_item.source_refs[0].relative_ref = "other.pdf".to_owned();
        assert_eq!(
            project_stage1_direct_formal_projection_state(&fixture, 1, &[detached_catalog_item])
                .expect_err("catalog and YCR formal boundaries must not diverge")
                .kind(),
            Stage1DirectPublishedRosterErrorKind::RosterInvalid
        );

        let mut stale_catalog_semantics = fixture.items[0].clone();
        stale_catalog_semantics.llm_semantics.category = Some("stale.category".to_owned());
        let same_ycr_state =
            project_stage1_direct_formal_projection_state(&fixture, 1, &[stale_catalog_semantics])
                .expect("the YCR, not a stale catalog semantic projection, owns the digest");
        assert_eq!(same_ycr_state.projection_sha256, state.projection_sha256);
    }

    #[test]
    fn catalog_projection_materializes_standard_identity_names() {
        let section = section(
            "session_names",
            "item-names",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "names",
            "names.epub",
        );
        let roster = build_roster(
            &document(vec![raw(section.clone())]),
            1,
            vec![section.clone()],
        )
        .expect("roster projects")
        .expect("roster exists");
        let mut record = section.data.accepted;
        record.fields = vec![
            yichen_contracts::ResourceStage1AcceptedField {
                field_id: "identity.original_title".to_owned(),
                status: ResourceStage1AcceptedFieldStatus::Value,
                value: Some(Value::String("陰陽師".to_owned())),
                provenance: Vec::new(),
                human_decision_ref: None,
            },
            yichen_contracts::ResourceStage1AcceptedField {
                field_id: "identity.translated_titles".to_owned(),
                status: ResourceStage1AcceptedFieldStatus::Value,
                value: Some(serde_json::json!([{
                    "name": "阴阳师",
                    "language": "zh-CN",
                    "translation_kind": "官方正式译名"
                }])),
                provenance: Vec::new(),
                human_decision_ref: None,
            },
            yichen_contracts::ResourceStage1AcceptedField {
                field_id: "identity.responsible_entities".to_owned(),
                status: ResourceStage1AcceptedFieldStatus::Value,
                value: Some(serde_json::json!([{"name": "梦枕貘", "role": "作者"}])),
                provenance: Vec::new(),
                human_decision_ref: None,
            },
        ];

        let item = project_catalog_item(&roster.items[0], &record)
            .expect("accepted identity projects into the standard item read model");

        assert_eq!(
            item.llm_semantics.names.official_original_names,
            vec!["陰陽師"]
        );
        assert_eq!(item.llm_semantics.names.chinese_names, vec!["阴阳师"]);
        assert_eq!(item.llm_semantics.creators, vec!["梦枕貘"]);
        assert_eq!(
            item.llm_semantics
                .pipeline_fields
                .get("identity.original_title")
                .and_then(Value::as_object)
                .and_then(|field| field.get("value")),
            Some(&Value::String("陰陽師".to_owned()))
        );
    }

    #[test]
    fn corrupt_known_section_blocks_older_roster_fallback() {
        let package = section(
            "session_old",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "old_package",
            ".",
        );
        let mut corrupt = raw(section(
            "session_new",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "new_package",
            ".",
        ));
        corrupt["data"]["data_digest"] = json!(digest(b'x'));
        let error =
            project_stage1_direct_published_roster(&document(vec![raw(package), corrupt]), 1)
                .expect_err("known corrupt section must block reuse");
        assert_eq!(
            error.kind(),
            Stage1DirectPublishedRosterErrorKind::PublishedSectionCorrupt
        );
    }

    #[test]
    fn duplicate_item_and_broken_parent_are_rejected() {
        let package = section(
            "session_new",
            "package-1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            "package",
            ".",
        );
        let first = section(
            "session_new",
            "1",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "first",
            "first.wav",
        );
        let duplicate = section(
            "session_new",
            "1",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "duplicate",
            "duplicate.wav",
        );
        assert_eq!(
            project_stage1_direct_published_roster(
                &document(vec![raw(package.clone()), raw(first), raw(duplicate)]),
                1,
            )
            .expect_err("duplicate item must fail")
            .kind(),
            Stage1DirectPublishedRosterErrorKind::RosterInvalid
        );

        let parent_item = section(
            "session_new",
            "2",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("package-1"),
            "parent_item",
            "parent.wav",
        );
        let nested_item = section(
            "session_new",
            "3",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("2"),
            "nested_item",
            "nested.wav",
        );
        assert_eq!(
            project_stage1_direct_published_roster(
                &document(vec![
                    raw(package.clone()),
                    raw(parent_item),
                    raw(nested_item),
                ]),
                1,
            )
            .expect_err("an item cannot parent another item")
            .kind(),
            Stage1DirectPublishedRosterErrorKind::RosterInvalid
        );

        let orphan = section(
            "session_new",
            "2",
            ResourceStage1PendingResourceTargetKind::Item,
            Some("missing-parent"),
            "orphan",
            "orphan.wav",
        );
        assert_eq!(
            project_stage1_direct_published_roster(&document(vec![raw(package), raw(orphan)]), 1,)
                .expect_err("missing parent must fail")
                .kind(),
            Stage1DirectPublishedRosterErrorKind::RosterInvalid
        );
    }

    #[test]
    fn document_without_direct_sections_returns_none() {
        assert!(
            project_stage1_direct_published_roster(
                &document(vec![json!({
                    "schema_id": "future.section",
                    "schema_version": 1
                })]),
                1,
            )
            .expect("unknown future section remains readable")
            .is_none()
        );
    }
}
