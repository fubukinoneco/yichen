use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::validation::{ContractValidationError, validate_identifier};
use crate::{
    RESOURCE_INDEX_FACT_MAX_ITEMS, RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID,
    ResourceManagerCatalogLoadResult, ResourceManagerItemIconChange,
    ResourceManagerItemIconDescriptor, ResourceStage1ReviewQueueBinding,
    RevisionedWritePrecondition,
};

pub const RESOURCE_STAGE1_DIRECT_PUBLISHED_ROSTER_SCHEMA_ID: &str =
    "yichen.resource.stage1_direct.published_roster";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexBoundaryExpandPatch {
    /// Optional current item replaced by its immediate children. An unresolved
    /// boundary review may not have an item yet, so `review_id` can be used
    /// without fabricating one.
    pub item_id: Option<String>,
    pub review_id: Option<String>,
    pub boundary_relative_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexBoundaryResolution {
    KeepAsItem,
    Exclude,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexBoundaryResolutionPatch {
    pub review_id: String,
    pub boundary_relative_path: String,
    pub resolution: ResourceIndexBoundaryResolution,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexContainingGroupMergePatch {
    /// The exact complete sibling set. The backend rejects subsets even when
    /// every supplied child otherwise belongs to the named group.
    pub child_item_ids: Vec<String>,
    pub containing_group: String,
    pub parent_boundary_relative_path: String,
}

/// Starts a new real Stage 1 background task from the review table's current
/// resource boundaries.
///
/// The precondition target is a discriminant, not a decorative label:
/// - `yichen.resource_index.fact_snapshot` preserves the legacy staged-fact
///   replacement contract. Empty `item_ids` selects every current item; a
///   non-empty list expands selected members to complete containing-group
///   units. `expected_generation` is the fact-snapshot generation.
/// - `yichen.resource.stage1_direct.published_roster` reruns exactly the
///   selected formal items through Stage 1 Direct. `item_ids` must be a
///   nonempty subset of the current formal roster; unselected approved facts
///   and unindexed placeholders remain unchanged. `expected_generation` is the
///   current YCR credential revision. No legacy fact snapshot is fabricated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexFactRerunRequest {
    pub entry_id: String,
    pub precondition: RevisionedWritePrecondition,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_document_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub item_ids: Vec<String>,
}

/// Immutable content fence for one exact Stage 1 resource-item selection.
///
/// `internal_group_key` identifies the selected replacement slot while
/// `expected_fact_sha256` fences only the listed items. A caller may therefore
/// re-index one item without implicitly selecting siblings in its folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexFactReplacementTarget {
    pub internal_group_key: String,
    pub item_ids: Vec<String>,
    pub expected_fact_sha256: String,
}

/// Frozen publication intent copied from task creation into each pending review
/// payload. Publication may advance unrelated sibling units, so replacement is
/// fenced by the logical target content rather than by a mutable whole-document
/// revision alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexFactReplacementFence {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_document_revision: u64,
    pub source_document_sha256: String,
    pub source_item_ids: Vec<String>,
    /// Exactly one target in a whole-package rerun owns replacement of
    /// package-scoped facts. Item/group reruns leave this false.
    #[serde(default)]
    pub replace_package_facts: bool,
    /// CAS digest for every package-owned fact being replaced.
    #[serde(default)]
    pub expected_package_facts_sha256: Option<String>,
    pub target: ResourceIndexFactReplacementTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "fence", rename_all = "snake_case")]
pub enum ResourceIndexFactPublicationIntent {
    #[default]
    Append,
    ReplaceExisting(ResourceIndexFactReplacementFence),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage1StructureNodeKind {
    File,
    Directory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1StructureNode {
    #[serde(default)]
    pub item_id: Option<String>,
    pub relative_path: String,
    pub parent_relative_path: String,
    pub display_name: String,
    pub kind: ResourceManagerStage1StructureNodeKind,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub size_bytes: Option<u64>,
    pub selected: bool,
    pub selectable: bool,
    #[serde(default)]
    pub icon: ResourceManagerItemIconDescriptor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1StructureLoadRequest {
    pub entry_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1StructureLoadResult {
    pub entry_id: String,
    pub package_name: String,
    pub nodes: Vec<ResourceManagerStage1StructureNode>,
    pub selected_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1StructureContinuationFence {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_draft_revision: u64,
    pub source_fence_sha256: String,
    pub review_binding: ResourceStage1ReviewQueueBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1StructureReplaceRequest {
    pub entry_id: String,
    pub selected_paths: Vec<String>,
    /// Present only when the operator is resolving the active Boundary review.
    /// The nested fence is all-or-nothing so an ordinary structure edit cannot
    /// accidentally acquire authority over a running Stage 1 session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub continuation: Option<ResourceManagerStage1StructureContinuationFence>,
    /// Sparse human-authored icon edits keyed by the selected boundary path.
    /// Missing keys retain the current icon.
    #[serde(default)]
    pub icon_changes_by_relative_path: BTreeMap<String, ResourceManagerItemIconChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1StructureReplaceResult {
    pub entry_id: String,
    pub selected_paths: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_item_count: u64,
    pub added_item_ids: Vec<String>,
    pub removed_item_ids: Vec<String>,
    /// The catalog row read back inside the same PostgreSQL transaction that
    /// committed the structure replacement. Callers must apply this value
    /// directly instead of racing a second catalog load.
    pub catalog: ResourceManagerCatalogLoadResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1CandidateRejectRequest {
    pub entry_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage1CandidateRejectResult {
    pub entry_id: String,
    pub rejected: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub discarded_candidate_count: u64,
}

impl ResourceIndexBoundaryExpandPatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.item_id.is_none() && self.review_id.is_none() {
            return Err(invalid(
                "resource_index_boundary_expand_patch",
                "requires an item or boundary-review identity",
            ));
        }
        if let Some(item_id) = &self.item_id {
            validate_identifier("boundary_expand.item_id", item_id)?;
        }
        if let Some(review_id) = &self.review_id {
            validate_identifier("boundary_expand.review_id", review_id)?;
        }
        validate_boundary_relative_path(
            "boundary_expand.boundary_relative_path",
            &self.boundary_relative_path,
        )
    }
}

impl ResourceIndexBoundaryResolutionPatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("boundary_resolution.review_id", &self.review_id)?;
        validate_boundary_relative_path(
            "boundary_resolution.boundary_relative_path",
            &self.boundary_relative_path,
        )?;
        if self.boundary_relative_path == "."
            && self.resolution == ResourceIndexBoundaryResolution::Exclude
        {
            return Err(invalid(
                "boundary_resolution.resolution",
                "the package root can be kept as one item or expanded, but not excluded",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexContainingGroupMergePatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.child_item_ids.is_empty()
            || self.child_item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.child_item_ids)
        {
            return Err(invalid(
                "containing_group_merge.child_item_ids",
                "must be a bounded sorted unique complete sibling set",
            ));
        }
        for item_id in &self.child_item_ids {
            validate_identifier("containing_group_merge.child_item_id", item_id)?;
        }
        validate_relationship_label(
            "containing_group_merge.containing_group",
            &self.containing_group,
        )?;
        validate_boundary_relative_path(
            "containing_group_merge.parent_boundary_relative_path",
            &self.parent_boundary_relative_path,
        )
    }
}

impl ResourceIndexFactRerunRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_fact_rerun.entry_id", &self.entry_id)?;
        self.precondition.validate()?;
        if !matches!(
            self.precondition.target_type.as_str(),
            RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID
                | RESOURCE_STAGE1_DIRECT_PUBLISHED_ROSTER_SCHEMA_ID
        ) || self.precondition.target_id != self.entry_id
            || self.precondition.expected_revision == 0
            || self.expected_document_revision == 0
            || self.expected_generation == 0
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.item_ids)
            || (self.precondition.target_type == RESOURCE_STAGE1_DIRECT_PUBLISHED_ROSTER_SCHEMA_ID
                && self.item_ids.is_empty())
        {
            return Err(invalid(
                "resource_index_fact_rerun",
                "contains an invalid CAS binding or item order",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("resource_index_fact_rerun.item_id", item_id)?;
        }
        Ok(())
    }
}

impl ResourceIndexFactReplacementTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_fact_replacement_target.internal_group_key",
            &self.internal_group_key,
        )?;
        if self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.item_ids)
            || !valid_sha256(&self.expected_fact_sha256)
        {
            return Err(invalid(
                "resource_index_fact_replacement_target",
                "requires a complete sorted item set and canonical fact digest",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("resource_index_fact_replacement_target.item_id", item_id)?;
        }
        Ok(())
    }
}

impl ResourceIndexFactReplacementFence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.target.validate()?;
        if self.source_document_revision == 0
            || !valid_sha256(&self.source_document_sha256)
            || self.source_item_ids.is_empty()
            || self.source_item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.source_item_ids)
            || self.replace_package_facts != self.expected_package_facts_sha256.is_some()
            || self
                .expected_package_facts_sha256
                .as_deref()
                .is_some_and(|digest| !valid_sha256(digest))
            || self
                .target
                .item_ids
                .iter()
                .any(|item_id| self.source_item_ids.binary_search(item_id).is_err())
        {
            return Err(invalid(
                "resource_index_fact_replacement_fence",
                "must bind an exact source document and a complete target subset",
            ));
        }
        for item_id in &self.source_item_ids {
            validate_identifier(
                "resource_index_fact_replacement_fence.source_item_id",
                item_id,
            )?;
        }
        Ok(())
    }
}

impl ResourceIndexFactPublicationIntent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Append => Ok(()),
            Self::ReplaceExisting(fence) => fence.validate(),
        }
    }
}

impl ResourceManagerStage1StructureNode {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(item_id) = &self.item_id {
            validate_identifier("stage1_structure.node.item_id", item_id)?;
        }
        validate_structure_relative_path(
            "stage1_structure.node.relative_path",
            &self.relative_path,
        )?;
        validate_structure_parent_path(
            "stage1_structure.node.parent_relative_path",
            &self.parent_relative_path,
        )?;
        let expected_parent = if self.relative_path == "." {
            ""
        } else {
            self.relative_path
                .rsplit_once('/')
                .map(|(parent, _)| parent)
                .unwrap_or(".")
        };
        let expected_name = self.relative_path.rsplit('/').next().unwrap_or_default();
        if self.parent_relative_path != expected_parent
            || self.relative_path != "." && self.display_name != expected_name
            || self.display_name.trim().is_empty()
            || self.display_name.len() > 255
            || self.display_name.contains('\0')
            || matches!(self.kind, ResourceManagerStage1StructureNodeKind::Directory)
                && self.size_bytes.is_some()
            || !self.selectable && self.selected
        {
            return Err(invalid(
                "stage1_structure.node",
                "contains inconsistent path, display, size, or selection fields",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerStage1StructureLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_structure_load.entry_id", &self.entry_id)
    }
}

impl ResourceManagerStage1StructureLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_structure_load_result.entry_id", &self.entry_id)?;
        if self.package_name.trim().is_empty()
            || self.package_name.len() > 255
            || self.package_name.contains('\0')
            || !is_sorted_unique_structure_paths(&self.selected_paths)
        {
            return Err(invalid(
                "stage1_structure_load_result",
                "contains invalid package or selected paths",
            ));
        }
        for path in &self.selected_paths {
            validate_structure_relative_path("stage1_structure_load_result.selected_path", path)?;
        }
        if structure_paths_overlap(&self.selected_paths) {
            return Err(invalid(
                "stage1_structure_load_result.selected_paths",
                "must not contain overlapping parent and descendant selections",
            ));
        }
        let mut prior = None;
        for node in &self.nodes {
            node.validate()?;
            if prior.is_some_and(|path: &str| path >= node.relative_path.as_str()) {
                return Err(invalid(
                    "stage1_structure_load_result.nodes",
                    "must use deterministic unique path order",
                ));
            }
            let expected_selected = self
                .selected_paths
                .binary_search(&node.relative_path)
                .is_ok();
            if node.selected != expected_selected {
                return Err(invalid(
                    "stage1_structure_load_result.nodes",
                    "selection flags must match selected_paths",
                ));
            }
            prior = Some(node.relative_path.as_str());
        }
        if self.selected_paths.iter().any(|path| {
            self.nodes
                .binary_search_by(|node| node.relative_path.as_str().cmp(path))
                .ok()
                .and_then(|index| self.nodes.get(index))
                .is_none_or(|node| !node.selectable)
        }) {
            return Err(invalid(
                "stage1_structure_load_result.selected_paths",
                "must refer to selectable directory nodes",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerStage1StructureReplaceRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_structure_replace.entry_id", &self.entry_id)?;
        validate_selected_structure_paths(&self.selected_paths)?;
        for (relative_path, change) in &self.icon_changes_by_relative_path {
            validate_structure_relative_path(
                "stage1_structure_replace.icon_relative_path",
                relative_path,
            )?;
            if self.selected_paths.binary_search(relative_path).is_err() {
                return Err(invalid(
                    "stage1_structure_replace.icon_relative_path",
                    "must identify one selected boundary",
                ));
            }
            change.validate()?;
        }
        if let Some(continuation) = &self.continuation {
            continuation.validate()?;
            if continuation.review_binding.entry_id != self.entry_id {
                return Err(invalid(
                    "stage1_structure_replace.continuation.review_binding.entry_id",
                    "must match the replaced entry",
                ));
            }
            if self.selected_paths.is_empty() {
                return Err(invalid(
                    "stage1_structure_replace.selected_paths",
                    "must be non-empty for an active Boundary continuation",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceManagerStage1StructureContinuationFence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "stage1_structure_replace.continuation.session_id",
            &self.session_id,
        )?;
        if self.generation == 0 || self.source_draft_revision == 0 {
            return Err(invalid(
                "stage1_structure_replace.continuation",
                "must contain positive generation and source draft revision",
            ));
        }
        if !valid_sha256(&self.source_fence_sha256) {
            return Err(invalid(
                "stage1_structure_replace.continuation.source_fence_sha256",
                "must be a lowercase SHA-256 digest",
            ));
        }
        self.review_binding.validate()
    }
}

impl ResourceManagerStage1StructureReplaceResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_structure_replace_result.entry_id", &self.entry_id)?;
        validate_selected_structure_paths(&self.selected_paths)?;
        self.catalog.validate()?;
        let Some(resource) = self
            .catalog
            .resources
            .iter()
            .find(|resource| resource.entry_id == self.entry_id)
        else {
            return Err(invalid(
                "stage1_structure_replace_result.catalog",
                "must contain the replaced resource",
            ));
        };
        let authoritative_paths = resource
            .items
            .iter()
            .flat_map(|item| &item.source_refs)
            .filter(|source| source.role == "resource_boundary")
            .map(|source| source.relative_ref.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if self.resource_item_count != resource.items.len() as u64
            || authoritative_paths != self.selected_paths
            || !is_sorted_unique_identifiers(&self.added_item_ids)
            || !is_sorted_unique_identifiers(&self.removed_item_ids)
            || self
                .added_item_ids
                .iter()
                .any(|item_id| self.removed_item_ids.binary_search(item_id).is_ok())
        {
            return Err(invalid(
                "stage1_structure_replace_result",
                "contains inconsistent item counts or item identities",
            ));
        }
        for item_id in self.added_item_ids.iter().chain(&self.removed_item_ids) {
            validate_identifier("stage1_structure_replace_result.item_id", item_id)?;
        }
        Ok(())
    }
}

impl ResourceManagerStage1CandidateRejectRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_candidate_reject.entry_id", &self.entry_id)
    }
}

impl ResourceManagerStage1CandidateRejectResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_candidate_reject_result.entry_id", &self.entry_id)?;
        if !self.rejected {
            return Err(invalid(
                "stage1_candidate_reject_result.rejected",
                "must confirm that the candidate was rejected",
            ));
        }
        Ok(())
    }
}

fn validate_selected_structure_paths(paths: &[String]) -> Result<(), ContractValidationError> {
    if paths.iter().any(|path| path == ".")
        || !is_sorted_unique_structure_paths(paths)
        || structure_paths_overlap(paths)
    {
        return Err(invalid(
            "stage1_structure.selected_paths",
            "must be a sorted unique non-overlapping non-root path set",
        ));
    }
    for path in paths {
        validate_structure_relative_path("stage1_structure.selected_path", path)?;
    }
    Ok(())
}

fn validate_structure_relative_path(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value == "." {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 4_096
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains(['\\', ':', '\0'])
        || value
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
    {
        return Err(invalid(field, "must be a normalized relative path"));
    }
    Ok(())
}

fn validate_structure_parent_path(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty() {
        Ok(())
    } else {
        validate_structure_relative_path(field, value)
    }
}

fn is_sorted_unique_structure_paths(paths: &[String]) -> bool {
    paths.windows(2).all(|pair| pair[0] < pair[1])
}

fn is_sorted_unique_identifiers(values: &[String]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn structure_paths_overlap(paths: &[String]) -> bool {
    paths.iter().enumerate().any(|(index, path)| {
        paths[index + 1..].iter().any(|other| {
            path == "."
                || other
                    .strip_prefix(path)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        })
    })
}

fn validate_boundary_relative_path(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 4_096
        || value.contains('\0')
        || value.contains('\\')
        || value.starts_with('/')
        || value.contains(':')
        || value
            .split('/')
            .any(|component| component.is_empty() || component == "..")
    {
        return Err(invalid(
            field,
            "must be a canonical path relative to the resource package",
        ));
    }
    Ok(())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn validate_relationship_label(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > 255 || value.contains(['/', '\\', '\0']) {
        return Err(invalid(
            field,
            "must be a bounded relationship label rather than a path",
        ));
    }
    Ok(())
}

fn is_sorted_unique(values: &[String]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RevisionedWritePrecondition;

    #[test]
    fn rerun_is_a_separate_revision_bound_background_task_request() {
        let request = ResourceIndexFactRerunRequest {
            entry_id: "entry-1".to_owned(),
            precondition: RevisionedWritePrecondition {
                target_type: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
                target_id: "entry-1".to_owned(),
                expected_revision: 4,
            },
            expected_document_revision: 9,
            expected_generation: 2,
            item_ids: vec!["item-1".to_owned()],
        };
        request.validate().expect("valid rerun request");

        let mut direct = request;
        direct.precondition.target_type =
            RESOURCE_STAGE1_DIRECT_PUBLISHED_ROSTER_SCHEMA_ID.to_owned();
        direct
            .validate()
            .expect("the same typed command accepts a direct published-roster CAS");
        direct.item_ids.clear();
        assert!(direct.validate().is_err());
    }

    #[test]
    fn stage1_structure_selection_allows_empty_and_rejects_invalid_paths() {
        ResourceManagerStage1StructureReplaceRequest {
            entry_id: "entry-1".to_owned(),
            selected_paths: Vec::new(),
            continuation: None,
            icon_changes_by_relative_path: BTreeMap::new(),
        }
        .validate()
        .expect("zero selected items returns the package to structure review");

        ResourceManagerStage1StructureReplaceRequest {
            entry_id: "entry-1".to_owned(),
            selected_paths: vec!["official/game.zip".to_owned(), "official/manga".to_owned()],
            continuation: None,
            icon_changes_by_relative_path: BTreeMap::new(),
        }
        .validate()
        .expect("valid full selected set");

        for selected_paths in [
            vec![".".to_owned()],
            vec!["official/manga".to_owned(), "official/game.zip".to_owned()],
            vec!["official".to_owned(), "official/manga".to_owned()],
            vec!["official/manga".to_owned(), "official/manga".to_owned()],
        ] {
            assert!(
                ResourceManagerStage1StructureReplaceRequest {
                    entry_id: "entry-1".to_owned(),
                    selected_paths,
                    continuation: None,
                    icon_changes_by_relative_path: BTreeMap::new(),
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn active_structure_continuation_requires_one_complete_exact_fence() {
        let continuation = ResourceManagerStage1StructureContinuationFence {
            session_id: "session-1".to_owned(),
            generation: 2,
            source_draft_revision: 3,
            source_fence_sha256: "a".repeat(64),
            review_binding: ResourceStage1ReviewQueueBinding {
                entry_id: "entry-1".to_owned(),
                unit_id: "unit-1".to_owned(),
                payload_sha256: "b".repeat(64),
                automatic_payload_sha256: "c".repeat(64),
                operator_revision: 4,
            },
        };
        ResourceManagerStage1StructureReplaceRequest {
            entry_id: "entry-1".to_owned(),
            selected_paths: vec!["official/game.zip".to_owned()],
            continuation: Some(continuation.clone()),
            icon_changes_by_relative_path: BTreeMap::new(),
        }
        .validate()
        .expect("active continuation has one complete exact fence");

        let mut empty = ResourceManagerStage1StructureReplaceRequest {
            entry_id: "entry-1".to_owned(),
            selected_paths: Vec::new(),
            continuation: Some(continuation.clone()),
            icon_changes_by_relative_path: BTreeMap::new(),
        };
        assert!(empty.validate().is_err());

        empty.selected_paths.push("official/game.zip".to_owned());
        empty.entry_id = "entry-2".to_owned();
        assert!(empty.validate().is_err());

        let mut invalid = continuation;
        invalid.source_fence_sha256 = "A".repeat(64);
        assert!(invalid.validate().is_err());
        invalid.source_fence_sha256 = "a".repeat(64);
        invalid.generation = 0;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn stage1_structure_result_accepts_an_authoritative_empty_roster() {
        let resource = serde_json::from_value(serde_json::json!({
            "entry_id": "entry-1",
            "resource_id": 1,
            "record_revision": 2,
            "package_name": "Package",
            "absolute_folder_path": r"C:\resources\Package",
            "credential_absolute_path": r"C:\resources\Package\Package.ycr",
            "credential_file_name": "Package.ycr",
            "credential_revision": 2,
            "credential_updated_at_unix_ms": 20,
            "credential_modified_at_unix_ms": 20,
            "credential_size_bytes": 1,
            "status": 0,
            "total_size_bytes": 1,
            "is_latest": null,
            "category": null,
            "keywords": [],
            "item_count": 0,
            "item_summary": [],
            "script_facts": {
                "boundary_kind": "directory",
                "primary_entry_ref": ".",
                "folder_modified_at_unix_ms": 20,
                "indexed_folder_modified_at_unix_ms": null,
                "total_size_bytes": 1,
                "observed_at_unix_ms": 20,
                "extractor_id": "resource.test",
                "extractor_version": "1",
                "completeness": "complete"
            },
            "llm_semantics": {},
            "items": [],
            "indexed_at_unix_ms": null,
            "update_detected": null
        }))
        .expect("empty resource projection");
        let result = ResourceManagerStage1StructureReplaceResult {
            entry_id: "entry-1".to_owned(),
            selected_paths: Vec::new(),
            resource_item_count: 0,
            added_item_ids: Vec::new(),
            removed_item_ids: vec!["item-a".to_owned()],
            catalog: ResourceManagerCatalogLoadResult {
                credential_read_pending: Some(false),
                scope: crate::ResourceManagerScanScope {
                    scan_scope_id: "scope-1".to_owned(),
                    root_display_name: "Resources".to_owned(),
                    activated_at_unix_ms: 1,
                    generation: 2,
                },
                resources: vec![resource],
                database_published_at_unix_ms: None,
                loaded_at_unix_ms: 20,
            },
        };

        result
            .validate()
            .expect("zero items is an authoritative formal structure");
    }
}
