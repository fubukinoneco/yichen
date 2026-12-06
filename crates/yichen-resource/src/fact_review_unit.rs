use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceIndexFactReviewUnit, ResourceIndexFactReviewUnitStatus, ResourceIndexFactSnapshot,
    ResourceManagerResourceItem,
};

const FACT_REVIEW_UNIT_ID_PREFIX: &str = "fact-review-";
const FACT_REVIEW_UNIT_ID_SCHEMA: &str = "yichen.resource_index.fact_review_unit.identity";
const FACT_REVIEW_UNIT_SCHEMA_VERSION: u16 = 2;
const FACT_REVIEW_GROUP_KEY_SCHEMA: &str = "yichen.resource_staged_execution.fact_unit_group_key";
const FACT_REVIEW_GROUP_KEY_PREFIX: &str = "fact-unit-group-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIndexFactReviewUnitErrorKind {
    InvalidSnapshot,
    InvalidResourceItem,
    InvalidReviewScope,
    ItemCoverageMismatch,
    InvalidReviewUnit,
    EncodingFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceIndexFactReviewUnitError {
    kind: ResourceIndexFactReviewUnitErrorKind,
}

impl ResourceIndexFactReviewUnitError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexFactReviewUnitErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceIndexFactReviewUnitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource fact review unit error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexFactReviewUnitError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexFactReviewUnitScope {
    pub item_ids: Vec<String>,
    pub boundary_relative_paths: Vec<String>,
    pub containing_group: Option<String>,
    pub internal_group_key: String,
}

/// Reconstructs one canonical fact-review unit per formal resource item.
/// `containing_group` remains a display relationship only; it never expands a
/// user's exact item selection into sibling work.
pub fn build_resource_index_fact_review_scopes(
    items: &[ResourceManagerResourceItem],
) -> Result<Vec<ResourceIndexFactReviewUnitScope>, ResourceIndexFactReviewUnitError> {
    if items.is_empty() {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem,
        ));
    }
    let mut item_ids = BTreeSet::new();
    let mut scopes = Vec::with_capacity(items.len());
    for item in items {
        item.validate()
            .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem))?;
        if !item_ids.insert(item.item_id.as_str()) {
            return Err(error(
                ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem,
            ));
        }
        let boundary_path = resource_item_boundary_path(item)?.to_owned();
        if let Some(group) = item.containing_group.as_deref() {
            let parent = boundary_item_parent_path(&boundary_path);
            if parent == "." || parent.rsplit('/').next() != Some(group) {
                return Err(error(
                    ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem,
                ));
            }
        }
        let grouped_item_ids = vec![item.item_id.clone()];
        let boundary_paths = vec![boundary_path];
        let internal_group_key = resource_index_fact_review_internal_group_key(
            item.containing_group.as_deref(),
            &boundary_paths,
        )?;
        scopes.push(ResourceIndexFactReviewUnitScope {
            item_ids: grouped_item_ids,
            boundary_relative_paths: boundary_paths,
            containing_group: item.containing_group.clone(),
            internal_group_key,
        });
    }
    scopes.sort_by(|left, right| left.item_ids[0].cmp(&right.item_ids[0]));
    Ok(scopes)
}

#[derive(Serialize)]
struct ReviewUnitIdentity<'a> {
    schema_id: &'static str,
    schema_version: u16,
    origin_run_id: &'a str,
    source_fingerprint_sha256: &'a str,
    item_ids: &'a [String],
}

/// Produces Stage 1 review units from already-decided resource-item boundaries.
///
/// The caller must provide the frozen execution-plan scopes. Grouping is bound
/// to complete boundary paths and their canonical machine key; the display-only
/// `containing_group` label never decides membership.
pub fn build_resource_index_fact_review_units(
    items: &[ResourceManagerResourceItem],
    snapshot: &ResourceIndexFactSnapshot,
    scopes: &[ResourceIndexFactReviewUnitScope],
    origin_run_id: &str,
    completed_at_unix_ms: u64,
) -> Result<Vec<ResourceIndexFactReviewUnit>, ResourceIndexFactReviewUnitError> {
    validate_review_scopes(items, snapshot, scopes)?;

    let mut units = Vec::with_capacity(scopes.len());
    for scope in scopes {
        let unit = ResourceIndexFactReviewUnit {
            unit_id: resource_index_fact_review_unit_id(
                origin_run_id,
                &snapshot.source_fingerprint_sha256,
                &scope.item_ids,
            )?,
            unit_fact_sha256: resource_index_fact_review_unit_sha256(snapshot, &scope.item_ids)?,
            source_fingerprint_sha256: snapshot.source_fingerprint_sha256.clone(),
            fact_generation: snapshot.generation,
            origin_run_id: origin_run_id.to_owned(),
            completed_at_unix_ms,
            status: ResourceIndexFactReviewUnitStatus::Pending,
            reviewed_at_unix_ms: None,
            item_ids: scope.item_ids.clone(),
            containing_group: scope.containing_group.clone(),
            internal_group_key: scope.internal_group_key.clone(),
        };
        unit.validate()
            .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::InvalidReviewUnit))?;
        units.push(unit);
    }
    units.sort_by(|left, right| left.item_ids[0].cmp(&right.item_ids[0]));
    validate_resource_index_fact_review_units(items, snapshot, scopes, &units)?;
    Ok(units)
}

/// Verifies that persisted units still match the complete atomic grouping
/// implied by the resource items and the current fact snapshot.
pub fn validate_resource_index_fact_review_units(
    items: &[ResourceManagerResourceItem],
    snapshot: &ResourceIndexFactSnapshot,
    scopes: &[ResourceIndexFactReviewUnitScope],
    units: &[ResourceIndexFactReviewUnit],
) -> Result<(), ResourceIndexFactReviewUnitError> {
    validate_review_scopes(items, snapshot, scopes)?;
    let expected_groups = scopes
        .iter()
        .map(|scope| {
            (
                scope.internal_group_key.clone(),
                (scope.item_ids.clone(), scope.containing_group.clone()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    if units.len() != expected_groups.len() {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
        ));
    }

    let mut actual_groups = BTreeMap::<String, (Vec<String>, Option<String>)>::new();
    let mut covered_items = BTreeSet::new();
    for unit in units {
        unit.validate()
            .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::InvalidReviewUnit))?;
        if unit.source_fingerprint_sha256 != snapshot.source_fingerprint_sha256
            || unit.fact_generation != snapshot.generation
            || unit.unit_id
                != resource_index_fact_review_unit_id(
                    &unit.origin_run_id,
                    &snapshot.source_fingerprint_sha256,
                    &unit.item_ids,
                )?
            || unit.unit_fact_sha256
                != resource_index_fact_review_unit_sha256(snapshot, &unit.item_ids)?
        {
            return Err(error(
                ResourceIndexFactReviewUnitErrorKind::InvalidReviewUnit,
            ));
        }
        if actual_groups
            .insert(
                unit.internal_group_key.clone(),
                (unit.item_ids.clone(), unit.containing_group.clone()),
            )
            .is_some()
            || unit
                .item_ids
                .iter()
                .any(|item_id| !covered_items.insert(item_id.clone()))
        {
            return Err(error(
                ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
            ));
        }
    }
    if actual_groups != expected_groups
        || covered_items != snapshot.item_ids.iter().cloned().collect()
    {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
        ));
    }
    Ok(())
}

/// Canonical machine key shared with the staged execution plan. A one-item
/// scope always includes that item's exact path; `containing_group` is display
/// context and cannot collapse siblings into one replacement slot. Multi-item
/// inputs retain the historical group key only for reading legacy snapshots.
pub fn resource_index_fact_review_internal_group_key(
    containing_group: Option<&str>,
    boundary_relative_paths: &[String],
) -> Result<String, ResourceIndexFactReviewUnitError> {
    if boundary_relative_paths.is_empty()
        || !strictly_sorted_unique(boundary_relative_paths)
        || boundary_relative_paths
            .iter()
            .any(|path| !valid_boundary_item_path(path))
    {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::InvalidReviewScope,
        ));
    }
    let first_parent = boundary_item_parent_path(&boundary_relative_paths[0]);
    if boundary_relative_paths
        .iter()
        .skip(1)
        .any(|path| boundary_item_parent_path(path) != first_parent)
    {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::InvalidReviewScope,
        ));
    }
    let boundary_identity = match containing_group {
        Some(group) => {
            if first_parent == "."
                || group.is_empty()
                || group.len() > 255
                || group.contains(['/', '\\'])
                || first_parent.rsplit('/').next() != Some(group)
            {
                return Err(error(
                    ResourceIndexFactReviewUnitErrorKind::InvalidReviewScope,
                ));
            }
            if boundary_relative_paths.len() == 1 {
                boundary_relative_paths[0].as_str()
            } else {
                first_parent
            }
        }
        None => {
            if boundary_relative_paths.len() != 1 || first_parent != "." {
                return Err(error(
                    ResourceIndexFactReviewUnitErrorKind::InvalidReviewScope,
                ));
            }
            boundary_relative_paths[0].as_str()
        }
    };
    let kind = if containing_group.is_some() && boundary_relative_paths.len() == 1 {
        "containing_group_item"
    } else if containing_group.is_some() {
        "containing_group"
    } else {
        "standalone_item"
    };
    let encoded = serde_json::to_vec(&(
        FACT_REVIEW_GROUP_KEY_SCHEMA,
        FACT_REVIEW_UNIT_SCHEMA_VERSION,
        kind,
        boundary_identity,
    ))
    .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::EncodingFailed))?;
    Ok(format!(
        "{FACT_REVIEW_GROUP_KEY_PREFIX}{}",
        sha256_hex(&encoded)
    ))
}

/// Returns the immutable publication identity for one run's atomic unit.
///
/// The logical replacement slot is `internal_group_key`; it deliberately does
/// not share this identifier. Including the originating run prevents a later
/// review of unchanged source bytes from colliding with a historical
/// PostgreSQL publication receipt for the same item set.
pub fn resource_index_fact_review_unit_id(
    origin_run_id: &str,
    source_fingerprint_sha256: &str,
    item_ids: &[String],
) -> Result<String, ResourceIndexFactReviewUnitError> {
    if !valid_run_id(origin_run_id)
        || !valid_sha256(source_fingerprint_sha256)
        || !valid_item_ids(item_ids)
    {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::InvalidReviewUnit,
        ));
    }
    let payload = ReviewUnitIdentity {
        schema_id: FACT_REVIEW_UNIT_ID_SCHEMA,
        schema_version: FACT_REVIEW_UNIT_SCHEMA_VERSION,
        origin_run_id,
        source_fingerprint_sha256,
        item_ids,
    };
    let encoded = serde_json::to_vec(&payload)
        .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::EncodingFailed))?;
    Ok(format!(
        "{FACT_REVIEW_UNIT_ID_PREFIX}{}",
        sha256_hex(&encoded)
    ))
}

/// Hashes only facts and classifications owned by the selected resource items.
/// Package-scoped facts and facts belonging to sibling units are excluded.
pub fn resource_index_fact_review_unit_sha256(
    snapshot: &ResourceIndexFactSnapshot,
    item_ids: &[String],
) -> Result<String, ResourceIndexFactReviewUnitError> {
    snapshot
        .canonical_item_subset_sha256(item_ids)
        .map_err(|source| {
            if source.field() == "resource_index_fact_review_unit.item_ids" {
                error(ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch)
            } else {
                error(ResourceIndexFactReviewUnitErrorKind::InvalidSnapshot)
            }
        })
}

fn validate_item_snapshot_coverage(
    items: &[ResourceManagerResourceItem],
    snapshot: &ResourceIndexFactSnapshot,
) -> Result<(), ResourceIndexFactReviewUnitError> {
    snapshot
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::InvalidSnapshot))?;
    let mut item_ids = BTreeSet::new();
    for item in items {
        item.validate()
            .map_err(|_| error(ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem))?;
        if !item_ids.insert(item.item_id.clone()) {
            return Err(error(
                ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
            ));
        }
    }
    if item_ids != snapshot.item_ids.iter().cloned().collect() {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
        ));
    }
    Ok(())
}

fn validate_review_scopes(
    items: &[ResourceManagerResourceItem],
    snapshot: &ResourceIndexFactSnapshot,
    scopes: &[ResourceIndexFactReviewUnitScope],
) -> Result<(), ResourceIndexFactReviewUnitError> {
    validate_item_snapshot_coverage(items, snapshot)?;
    if scopes.is_empty() {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::InvalidReviewScope,
        ));
    }
    let items_by_id = items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let mut covered_item_ids = BTreeSet::new();
    let mut covered_boundary_paths = BTreeSet::new();
    let mut internal_group_keys = BTreeSet::new();
    for scope in scopes {
        if scope.item_ids.len() != scope.boundary_relative_paths.len()
            || !valid_item_ids(&scope.item_ids)
            || !strictly_sorted_unique(&scope.boundary_relative_paths)
            || scope.internal_group_key
                != resource_index_fact_review_internal_group_key(
                    scope.containing_group.as_deref(),
                    &scope.boundary_relative_paths,
                )?
            || !internal_group_keys.insert(scope.internal_group_key.as_str())
        {
            return Err(error(
                ResourceIndexFactReviewUnitErrorKind::InvalidReviewScope,
            ));
        }
        for item_id in &scope.item_ids {
            let item = items_by_id
                .get(item_id.as_str())
                .ok_or_else(|| error(ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch))?;
            let boundary_path = resource_item_boundary_path(item)?;
            if item.containing_group != scope.containing_group
                || scope
                    .boundary_relative_paths
                    .binary_search_by(|path| path.as_str().cmp(boundary_path))
                    .is_err()
                || !covered_item_ids.insert(item_id.as_str())
                || !covered_boundary_paths.insert(boundary_path)
            {
                return Err(error(
                    ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
                ));
            }
        }
    }
    if covered_item_ids != snapshot.item_ids.iter().map(String::as_str).collect()
        || covered_boundary_paths.len() != items.len()
    {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::ItemCoverageMismatch,
        ));
    }
    Ok(())
}

fn resource_item_boundary_path(
    item: &ResourceManagerResourceItem,
) -> Result<&str, ResourceIndexFactReviewUnitError> {
    let mut boundaries = item
        .source_refs
        .iter()
        .filter(|source_ref| source_ref.role == "resource_boundary");
    let boundary_path = boundaries
        .next()
        .map(|source_ref| source_ref.relative_ref.as_str())
        .filter(|_| boundaries.next().is_none())
        .ok_or_else(|| error(ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem))?;
    if !valid_boundary_item_path(boundary_path) {
        return Err(error(
            ResourceIndexFactReviewUnitErrorKind::InvalidResourceItem,
        ));
    }
    Ok(boundary_path)
}

fn boundary_item_parent_path(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |(parent, _)| parent)
}

fn valid_boundary_item_path(path: &str) -> bool {
    if path == "." {
        return true;
    }
    !path.is_empty()
        && path.len() <= 4_096
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains('\\')
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn strictly_sorted_unique(values: &[String]) -> bool {
    values.windows(2).all(|window| window[0] < window[1])
}

fn valid_item_ids(item_ids: &[String]) -> bool {
    !item_ids.is_empty()
        && item_ids.windows(2).all(|pair| pair[0] < pair[1])
        && item_ids.iter().all(|item_id| {
            !item_id.is_empty()
                && item_id.len() <= 128
                && item_id.is_ascii()
                && !item_id.chars().any(char::is_whitespace)
        })
}

fn valid_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id.len() <= 128
        && run_id.is_ascii()
        && !run_id.chars().any(char::is_whitespace)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

const fn error(kind: ResourceIndexFactReviewUnitErrorKind) -> ResourceIndexFactReviewUnitError {
    ResourceIndexFactReviewUnitError { kind }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID, RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        ResourceBoundaryKind, ResourceIndexClassificationFact, ResourceIndexClassificationValue,
        ResourceIndexFactKey, ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind,
        ResourceIndexFieldValue, ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue,
        ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
        ResourceManagerItemScriptFacts, ResourceManagerSourceRef,
    };

    use super::*;

    fn provenance() -> ResourceIndexFactProvenance {
        ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_model".to_owned(),
            run_id: Some("run-1".to_owned()),
            model_ref: Some("ollama/model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: 1,
        }
    }

    fn snapshot(item_ids: &[&str], source: char) -> ResourceIndexFactSnapshot {
        let item_ids = item_ids
            .iter()
            .map(|item_id| (*item_id).to_owned())
            .collect::<Vec<_>>();
        ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 1,
            generation: 1,
            credential_revision: 1,
            source_fingerprint_sha256: source.to_string().repeat(64),
            item_ids: item_ids.clone(),
            required_facts: item_ids
                .iter()
                .map(|item_id| ResourceIndexFactKey {
                    item_id: Some(item_id.clone()),
                    field_id: "identity.title".to_owned(),
                })
                .collect(),
            script_values: Vec::new(),
            generated_values: item_ids
                .iter()
                .map(|item_id| ResourceIndexGeneratedFactValue {
                    item_id: Some(item_id.clone()),
                    value: ResourceIndexFieldValue {
                        field_id: "identity.title".to_owned(),
                        status: ResourceIndexFieldValueStatus::Known,
                        values: vec![json!(format!("Title {item_id}"))],
                        evidence_urls: Vec::new(),
                    },
                    provenance: provenance(),
                })
                .collect(),
            human_overrides: Vec::new(),
            classifications: item_ids
                .iter()
                .map(|item_id| ResourceIndexClassificationFact {
                    item_id: item_id.clone(),
                    generated: ResourceIndexClassificationValue {
                        status: ResourceIndexFieldValueStatus::Known,
                        classification_id: Some("document.artbook".to_owned()),
                        confidence_basis_points: Some(9_000),
                        rationale: Some("Fixture classification".to_owned()),
                        provenance: provenance(),
                    },
                    human_override: None,
                })
                .collect(),
            requires_review: true,
            captured_at_unix_ms: 1,
        }
    }

    fn item(item_id: &str, containing_group: Option<&str>) -> ResourceManagerResourceItem {
        let boundary_path = containing_group.map_or_else(
            || format!("{item_id}.bin"),
            |group| format!("{group}/{item_id}.bin"),
        );
        item_at(item_id, containing_group, &boundary_path)
    }

    fn item_at(
        item_id: &str,
        containing_group: Option<&str>,
        boundary_path: &str,
    ) -> ResourceManagerResourceItem {
        ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec![format!("{item_id}.bin")],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: containing_group.map(str::to_owned),
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: boundary_path.to_owned(),
                role: "resource_boundary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: None,
                inspected_at_unix_ms: 1,
                detected_formats: Vec::new(),
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn scopes(items: &[ResourceManagerResourceItem]) -> Vec<ResourceIndexFactReviewUnitScope> {
        build_resource_index_fact_review_scopes(items).expect("item scopes")
    }

    #[test]
    fn standalone_items_form_independent_review_units() {
        let snapshot = snapshot(&["item-1", "item-2"], 'a');
        let items = vec![item("item-1", None), item("item-2", None)];
        let scopes = scopes(&items);
        let units = build_resource_index_fact_review_units(&items, &snapshot, &scopes, "run-1", 2)
            .expect("standalone units");

        assert_eq!(units.len(), 2);
        assert_eq!(units[0].item_ids, ["item-1"]);
        assert_eq!(units[1].item_ids, ["item-2"]);
        assert!(units.iter().all(|unit| unit.containing_group.is_none()));
    }

    #[test]
    fn containing_group_is_display_only_for_review_units() {
        let snapshot = snapshot(&["item-1", "item-2", "item-3"], 'a');
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
            item("item-3", None),
        ];
        let scopes = scopes(&items);
        let units = build_resource_index_fact_review_units(&items, &snapshot, &scopes, "run-1", 2)
            .expect("grouped units");

        assert_eq!(units.len(), 3);
        assert_eq!(units[0].item_ids, ["item-1"]);
        assert_eq!(units[0].containing_group.as_deref(), Some("artbooks"));
        assert_eq!(units[1].item_ids, ["item-2"]);
        assert_eq!(units[2].item_ids, ["item-3"]);
    }

    #[test]
    fn same_group_label_never_defines_unit_identity() {
        let first_snapshot = snapshot(&["item-1", "item-2"], 'a');
        let second_snapshot = snapshot(&["item-1", "item-2"], 'b');
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
        ];
        let scopes = scopes(&items);
        let first =
            build_resource_index_fact_review_units(&items, &first_snapshot, &scopes, "run-1", 2)
                .expect("first package");
        let second =
            build_resource_index_fact_review_units(&items, &second_snapshot, &scopes, "run-2", 2)
                .expect("second package");

        assert_ne!(first[0].unit_id, second[0].unit_id);
        assert_eq!(first[0].containing_group, second[0].containing_group);
    }

    #[test]
    fn identical_group_labels_under_different_parent_paths_never_merge() {
        let snapshot = snapshot(&["item-1", "item-2"], 'a');
        let items = vec![
            item_at("item-1", Some("artbooks"), "a/artbooks/first.bin"),
            item_at("item-2", Some("artbooks"), "b/artbooks/second.bin"),
        ];
        let scopes = scopes(&items);
        let units = build_resource_index_fact_review_units(&items, &snapshot, &scopes, "run-1", 2)
            .expect("path-disambiguated units");

        assert_eq!(units.len(), 2);
        assert_eq!(units[0].containing_group.as_deref(), Some("artbooks"));
        assert_eq!(units[1].containing_group.as_deref(), Some("artbooks"));
        assert_ne!(units[0].internal_group_key, units[1].internal_group_key);
    }

    #[test]
    fn partial_or_duplicate_group_membership_is_rejected() {
        let snapshot = snapshot(&["item-1", "item-2"], 'a');
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
        ];
        let scopes = scopes(&items);
        let units = build_resource_index_fact_review_units(&items, &snapshot, &scopes, "run-1", 2)
            .expect("complete group");

        let mut partial = units.clone();
        partial[0].item_ids.pop();
        assert!(
            validate_resource_index_fact_review_units(&items, &snapshot, &scopes, &partial)
                .is_err()
        );

        let mut duplicate = units;
        duplicate[0].item_ids.push("item-1".to_owned());
        assert!(
            validate_resource_index_fact_review_units(&items, &snapshot, &scopes, &duplicate)
                .is_err()
        );
    }

    #[test]
    fn unit_digest_excludes_sibling_facts_but_tracks_member_facts() {
        let snapshot = snapshot(&["item-1", "item-2"], 'a');
        let selected = vec!["item-1".to_owned()];
        let baseline =
            resource_index_fact_review_unit_sha256(&snapshot, &selected).expect("baseline digest");

        let mut sibling_changed = snapshot.clone();
        sibling_changed.generated_values[1].value.values = vec![json!("Changed sibling")];
        assert_eq!(
            resource_index_fact_review_unit_sha256(&sibling_changed, &selected)
                .expect("sibling digest"),
            baseline
        );

        let mut member_changed = snapshot;
        member_changed.generated_values[0].value.values = vec![json!("Changed member")];
        assert_ne!(
            resource_index_fact_review_unit_sha256(&member_changed, &selected)
                .expect("member digest"),
            baseline
        );
    }
}
