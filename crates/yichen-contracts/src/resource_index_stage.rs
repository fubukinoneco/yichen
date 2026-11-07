use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, ResourceIndexArtifactRef, RevisionedWriteConflict,
    RevisionedWriteConflictKind, RevisionedWritePrecondition,
    validate_resource_index_artifact_refs,
};

pub const RESOURCE_INDEX_STAGE_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID: &str = "yichen.resource_index.fact_snapshot";
pub const RESOURCE_INDEX_FACT_MAX_ITEMS: usize = 16_384;
pub const RESOURCE_INDEX_FACT_MAX_FIELD_DEFINITIONS: usize = 512;
/// Entry count is distinct from the number of field definitions: one field
/// definition may be materialized for every item. The actual persisted memory
/// ceiling remains the YCR input byte limit enforced by its codec.
pub const RESOURCE_INDEX_FACT_MAX_ENTRIES: usize =
    RESOURCE_INDEX_FACT_MAX_ITEMS * 8 + RESOURCE_INDEX_FACT_MAX_FIELD_DEFINITIONS;
pub const RESOURCE_INDEX_FACT_MAX_VALUES: usize = 64;
pub const RESOURCE_INDEX_FACT_MAX_EVIDENCE_URLS: usize = 16;
pub const RESOURCE_INDEX_FACT_MAX_PATCHES: usize = 512;
pub const RESOURCE_INDEX_STAGE_MAX_RECEIPTS: usize = 512;
pub const RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES: usize = 4_096;
pub const RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS: usize = RESOURCE_INDEX_FACT_MAX_ITEMS;

/// A field state is semantic data, not presentation text. In particular,
/// `NotAvailable` is rendered as "暂无" by clients and never stored as a
/// presentation string. `Unknown` means the model could not establish whether
/// a value exists and therefore still requires review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexFieldValueStatus {
    Known,
    NotAvailable,
    #[default]
    Unknown,
    Conflict,
    NeedsConfirmation,
}

impl ResourceIndexFieldValueStatus {
    /// Every structurally valid semantic decision ends the automatic attempt.
    ///
    /// This is deliberately different from human review acceptance:
    /// `Unknown`, `Conflict`, and `NeedsConfirmation` are frozen for review
    /// rather than retried as if they were malformed model output.
    #[must_use]
    pub const fn is_automatic_decision_complete(self) -> bool {
        true
    }

    /// Compatibility name used by persisted Stage 1 checkpoints.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        self.is_automatic_decision_complete()
    }

    /// Only concrete values and an explicit bounded "not available" decision
    /// pass review without a human replacement.
    #[must_use]
    pub const fn passes_review(self) -> bool {
        matches!(self, Self::Known | Self::NotAvailable)
    }
}

/// Provider-neutral field output shared by fact indexing and pipeline nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFieldValue {
    pub field_id: String,
    pub status: ResourceIndexFieldValueStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub values: Vec<Value>,
    pub evidence_urls: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexFactProvenanceKind {
    Script,
    ModelGenerated,
    /// A real Stage 1 field slot created or cleared by a human boundary
    /// decision before another model pass. It is intentionally distinct from
    /// `ModelGenerated`: no model, run, source, or inferred answer exists yet.
    ReviewPending,
    HumanOverride,
    #[default]
    LegacyImport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFactProvenance {
    pub kind: ResourceIndexFactProvenanceKind,
    pub producer_id: String,
    pub run_id: Option<String>,
    pub model_ref: Option<String>,
    pub source_urls: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub recorded_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFactKey {
    pub item_id: Option<String>,
    pub field_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexScriptFactValue {
    pub item_id: Option<String>,
    pub value: ResourceIndexFieldValue,
    pub provenance: ResourceIndexFactProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexGeneratedFactValue {
    pub item_id: Option<String>,
    pub value: ResourceIndexFieldValue,
    pub provenance: ResourceIndexFactProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexHumanFactOverride {
    pub item_id: Option<String>,
    pub value: ResourceIndexFieldValue,
    pub provenance: ResourceIndexFactProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexClassificationValue {
    pub status: ResourceIndexFieldValueStatus,
    pub classification_id: Option<String>,
    pub confidence_basis_points: Option<u16>,
    pub rationale: Option<String>,
    pub provenance: ResourceIndexFactProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexClassificationFact {
    pub item_id: String,
    pub generated: ResourceIndexClassificationValue,
    pub human_override: Option<ResourceIndexClassificationValue>,
}

impl ResourceIndexClassificationFact {
    #[must_use]
    pub fn effective(&self) -> &ResourceIndexClassificationValue {
        self.human_override.as_ref().unwrap_or(&self.generated)
    }

    #[must_use]
    pub fn is_resolved(&self) -> bool {
        self.effective().status == ResourceIndexFieldValueStatus::Known
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFactSnapshot {
    pub schema_id: String,
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    /// Fact-stage executions increment generation. Human CAS patches increment
    /// only snapshot/document revisions and preserve this value.
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub source_fingerprint_sha256: String,
    pub item_ids: Vec<String>,
    pub required_facts: Vec<ResourceIndexFactKey>,
    pub script_values: Vec<ResourceIndexScriptFactValue>,
    pub generated_values: Vec<ResourceIndexGeneratedFactValue>,
    pub human_overrides: Vec<ResourceIndexHumanFactOverride>,
    pub classifications: Vec<ResourceIndexClassificationFact>,
    /// Only snapshots produced by the current staged workflow enter the
    /// mandatory human review gate. Historical snapshots deserialize false and
    /// omit the field from their canonical digest.
    #[serde(default, skip_serializing_if = "is_false")]
    pub requires_review: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub captured_at_unix_ms: u64,
}

#[derive(Serialize)]
struct ResourceIndexFactReviewUnitDigest<'a> {
    schema_id: &'static str,
    schema_version: u16,
    source_fingerprint_sha256: &'a str,
    fact_generation: u64,
    item_ids: &'a [String],
    required_facts: Vec<&'a ResourceIndexFactKey>,
    script_values: Vec<&'a ResourceIndexScriptFactValue>,
    generated_values: Vec<&'a ResourceIndexGeneratedFactValue>,
    human_overrides: Vec<&'a ResourceIndexHumanFactOverride>,
    classifications: Vec<&'a ResourceIndexClassificationFact>,
}

#[derive(Serialize)]
struct ResourceIndexFactReplacementTargetDigest<'a> {
    schema_id: &'static str,
    schema_version: u16,
    item_ids: &'a [String],
    required_facts: Vec<&'a ResourceIndexFactKey>,
    script_values: Vec<&'a ResourceIndexScriptFactValue>,
    generated_values: Vec<&'a ResourceIndexGeneratedFactValue>,
    human_overrides: Vec<&'a ResourceIndexHumanFactOverride>,
    classifications: Vec<&'a ResourceIndexClassificationFact>,
}

impl ResourceIndexFactSnapshot {
    /// Returns the single contract-defined digest used by every stage receipt.
    ///
    /// The snapshot is encoded with its schema-defined serde field order and
    /// hashed as UTF-8 JSON. Keeping this operation on the contract type avoids
    /// subtly different receipt digests at individual write sites.
    pub fn canonical_sha256(&self) -> Result<String, ContractValidationError> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|_| {
            invalid(
                "resource_index_fact_snapshot",
                "cannot be encoded for its canonical digest",
            )
        })?;
        Ok(sha256_hex(&bytes))
    }

    /// Returns the canonical digest of only the item-scoped facts and
    /// classifications owned by one complete review unit.
    pub fn canonical_item_subset_sha256(
        &self,
        item_ids: &[String],
    ) -> Result<String, ContractValidationError> {
        self.validate()?;
        self.canonical_item_subset_sha256_validated(item_ids)
    }

    /// Returns the logical compare-and-swap digest for one replacement target.
    ///
    /// Unlike the review-unit digest, this intentionally excludes package-wide
    /// source fingerprint and fact generation. Publishing a reviewed sibling
    /// may advance those global values without changing this target's content,
    /// so a later independently reviewed sibling must remain publishable.
    pub fn canonical_item_content_sha256(
        &self,
        item_ids: &[String],
    ) -> Result<String, ContractValidationError> {
        self.validate()?;
        if item_ids.is_empty()
            || item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(item_ids)
            || item_ids
                .iter()
                .any(|item_id| self.item_ids.binary_search(item_id).is_err())
        {
            return Err(invalid(
                "resource_index_fact_replacement_target.item_ids",
                "must be a sorted unique non-empty subset of the fact snapshot",
            ));
        }
        let selected = |item_id: Option<&String>| {
            item_id.is_some_and(|item_id| item_ids.binary_search(item_id).is_ok())
        };
        let payload = ResourceIndexFactReplacementTargetDigest {
            schema_id: "yichen.resource_index.fact_replacement_target.content",
            schema_version: 1,
            item_ids,
            required_facts: self
                .required_facts
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            script_values: self
                .script_values
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            generated_values: self
                .generated_values
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            human_overrides: self
                .human_overrides
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            classifications: self
                .classifications
                .iter()
                .filter(|classification| item_ids.binary_search(&classification.item_id).is_ok())
                .collect(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(|_| {
            invalid(
                "resource_index_fact_replacement_target",
                "cannot be encoded for its canonical digest",
            )
        })?;
        Ok(sha256_hex(&bytes))
    }

    fn canonical_item_subset_sha256_validated(
        &self,
        item_ids: &[String],
    ) -> Result<String, ContractValidationError> {
        if item_ids.is_empty()
            || item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(item_ids)
            || item_ids
                .iter()
                .any(|item_id| self.item_ids.binary_search(item_id).is_err())
        {
            return Err(invalid(
                "resource_index_fact_review_unit.item_ids",
                "must be a sorted unique non-empty subset of the fact snapshot",
            ));
        }
        let selected = |item_id: Option<&String>| {
            item_id.is_some_and(|item_id| item_ids.binary_search(item_id).is_ok())
        };
        let payload = ResourceIndexFactReviewUnitDigest {
            schema_id: "yichen.resource_index.fact_review_unit.facts",
            schema_version: 1,
            source_fingerprint_sha256: &self.source_fingerprint_sha256,
            fact_generation: self.generation,
            item_ids,
            required_facts: self
                .required_facts
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            script_values: self
                .script_values
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            generated_values: self
                .generated_values
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            human_overrides: self
                .human_overrides
                .iter()
                .filter(|fact| selected(fact.item_id.as_ref()))
                .collect(),
            classifications: self
                .classifications
                .iter()
                .filter(|classification| item_ids.binary_search(&classification.item_id).is_ok())
                .collect(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(|_| {
            invalid(
                "resource_index_fact_review_unit",
                "cannot be encoded for its canonical digest",
            )
        })?;
        Ok(sha256_hex(&bytes))
    }

    /// Missing required fields and `needs_confirmation` remain non-terminal.
    /// An explicit unknown is terminal, but is still not sufficient to route
    /// an item into a classification pipeline.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        let effective = self.effective_field_statuses();
        self.required_facts.iter().all(|key| {
            effective
                .get(key)
                .is_some_and(|status| status.is_terminal())
        }) && self
            .classifications
            .iter()
            .all(|classification| classification.effective().status.is_terminal())
    }

    /// Stage 2 requires a terminal fact snapshot and a concrete registered
    /// classification for every item. Explicit `unknown` therefore blocks it.
    #[must_use]
    pub fn can_enter_classification_stage(&self) -> bool {
        let effective = self.effective_field_statuses();
        self.is_terminal()
            && self.required_facts.iter().all(|key| {
                effective
                    .get(key)
                    .is_some_and(|status| status.passes_review())
            })
            && !self.classifications.is_empty()
            && self
                .classifications
                .iter()
                .all(ResourceIndexClassificationFact::is_resolved)
    }

    /// Human review can acknowledge only model-authored effective values that
    /// are concrete. Script facts are fixed evidence and do not become red
    /// review fields merely because a probe reports `unknown`.
    #[must_use]
    pub fn is_review_complete(&self) -> bool {
        let overrides = self
            .human_overrides
            .iter()
            .map(|fact| {
                (
                    fact_key(fact.item_id.as_ref(), &fact.value),
                    fact.value.status,
                )
            })
            .collect::<BTreeMap<_, _>>();
        self.generated_values.iter().all(|fact| {
            matches!(
                overrides
                    .get(&fact_key(fact.item_id.as_ref(), &fact.value))
                    .copied()
                    .unwrap_or(fact.value.status),
                status if status.passes_review()
            )
        }) && self.classifications.iter().all(|classification| {
            let effective = classification.effective();
            effective.status == ResourceIndexFieldValueStatus::Known
                && effective
                    .classification_id
                    .as_ref()
                    .is_some_and(|classification_id| !classification_id.trim().is_empty())
        })
    }

    /// Returns whether one resource-item row has concrete effective model
    /// facts and a concrete classification. This is the unit used by partial
    /// review saves; package-level script facts remain immutable evidence.
    #[must_use]
    pub fn is_item_review_complete(&self, item_id: &str) -> bool {
        if !self.item_ids.iter().any(|candidate| candidate == item_id) {
            return false;
        }
        let overrides = self
            .human_overrides
            .iter()
            .filter(|fact| fact.item_id.as_deref() == Some(item_id))
            .map(|fact| (fact.value.field_id.as_str(), fact.value.status))
            .collect::<BTreeMap<_, _>>();
        self.generated_values
            .iter()
            .filter(|fact| fact.item_id.as_deref() == Some(item_id))
            .all(|fact| {
                overrides
                    .get(fact.value.field_id.as_str())
                    .copied()
                    .unwrap_or(fact.value.status)
                    .passes_review()
            })
            && self
                .classifications
                .iter()
                .find(|classification| classification.item_id == item_id)
                .is_some_and(|classification| {
                    let effective = classification.effective();
                    effective.status == ResourceIndexFieldValueStatus::Known
                        && effective
                            .classification_id
                            .as_ref()
                            .is_some_and(|classification_id| !classification_id.trim().is_empty())
                })
    }

    fn effective_field_statuses(
        &self,
    ) -> BTreeMap<ResourceIndexFactKey, ResourceIndexFieldValueStatus> {
        let mut values = BTreeMap::new();
        for fact in &self.script_values {
            values.insert(
                fact_key(fact.item_id.as_ref(), &fact.value),
                fact.value.status,
            );
        }
        for fact in &self.generated_values {
            values.insert(
                fact_key(fact.item_id.as_ref(), &fact.value),
                fact.value.status,
            );
        }
        for fact in &self.human_overrides {
            values.insert(
                fact_key(fact.item_id.as_ref(), &fact.value),
                fact.value.status,
            );
        }
        values
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_STAGE_SCHEMA_VERSION
            || self.revision == 0
            || self.generation == 0
            || self.credential_revision == 0
            || !valid_sha256(&self.source_fingerprint_sha256)
            || self.captured_at_unix_ms == 0
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.item_ids)
            || self.required_facts.len() > RESOURCE_INDEX_FACT_MAX_ENTRIES
            || !is_sorted_unique(&self.required_facts)
        {
            return Err(invalid(
                "resource_index_fact_snapshot",
                "contains an invalid schema, source, or ordering",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("fact_snapshot.item_id", item_id)?;
        }
        for key in &self.required_facts {
            key.validate()?;
            validate_item_membership(key.item_id.as_ref(), &self.item_ids)?;
        }
        validate_fact_layer(
            "fact_snapshot.script_values",
            &self.script_values,
            &self.item_ids,
            ResourceIndexFactProvenanceKind::Script,
        )?;
        validate_fact_layer(
            "fact_snapshot.generated_values",
            &self.generated_values,
            &self.item_ids,
            ResourceIndexFactProvenanceKind::ModelGenerated,
        )?;
        validate_fact_layer(
            "fact_snapshot.human_overrides",
            &self.human_overrides,
            &self.item_ids,
            ResourceIndexFactProvenanceKind::HumanOverride,
        )?;

        let script_keys = self
            .script_values
            .iter()
            .map(|fact| fact_key(fact.item_id.as_ref(), &fact.value))
            .collect::<BTreeSet<_>>();
        let generated_keys = self
            .generated_values
            .iter()
            .map(|fact| fact_key(fact.item_id.as_ref(), &fact.value))
            .collect::<BTreeSet<_>>();
        let field_definitions = script_keys
            .iter()
            .chain(&generated_keys)
            .chain(self.required_facts.iter())
            .map(|key| key.field_id.as_str())
            .collect::<BTreeSet<_>>();
        if field_definitions.len() > RESOURCE_INDEX_FACT_MAX_FIELD_DEFINITIONS {
            return Err(invalid(
                "resource_index_fact_snapshot",
                "exceeds the fact field-definition limit",
            ));
        }
        if !script_keys.is_disjoint(&generated_keys) {
            return Err(invalid(
                "fact_snapshot.generated_values",
                "must not overwrite script facts",
            ));
        }
        let base_keys = script_keys
            .union(&generated_keys)
            .cloned()
            .collect::<BTreeSet<_>>();
        if self
            .required_facts
            .iter()
            .any(|key| !base_keys.contains(key))
            || self
                .human_overrides
                .iter()
                .any(|fact| !generated_keys.contains(&fact_key(fact.item_id.as_ref(), &fact.value)))
        {
            return Err(invalid(
                "resource_index_fact_snapshot",
                "must bind required facts to a base and overrides to generated facts only",
            ));
        }

        if self.classifications.len() != self.item_ids.len()
            || self
                .classifications
                .iter()
                .map(|classification| classification.item_id.as_str())
                .ne(self.item_ids.iter().map(String::as_str))
        {
            return Err(invalid(
                "fact_snapshot.classifications",
                "must contain one ordered classification per item",
            ));
        }
        for classification in &self.classifications {
            classification.validate()?;
        }
        Ok(())
    }
}

const fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexStageReceiptStatus {
    Completed,
    Blocked,
    #[default]
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFactsReceipt {
    pub receipt_id: String,
    pub run_id: String,
    pub status: ResourceIndexStageReceiptStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_snapshot_revision: u64,
    pub fact_snapshot_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexClassificationReceipt {
    pub receipt_id: String,
    pub run_id: String,
    pub status: ResourceIndexStageReceiptStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_snapshot_revision: u64,
    pub fact_snapshot_sha256: String,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    pub item_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexKnowledgeReceipt {
    pub receipt_id: String,
    pub run_id: String,
    pub status: ResourceIndexStageReceiptStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_snapshot_revision: u64,
    pub fact_snapshot_sha256: String,
    pub classification_receipt_ids: Vec<String>,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexStageReceipts {
    pub facts: Option<ResourceIndexFactsReceipt>,
    pub classifications: Vec<ResourceIndexClassificationReceipt>,
    pub knowledge: Vec<ResourceIndexKnowledgeReceipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexStageExecutionMode {
    /// Read-only compatibility state for documents created before staged
    /// indexing. New executions must choose one of the explicit modes below.
    #[default]
    LegacyMonolith,
    Automatic,
    FactsOnly,
    ClassificationPipeline,
}

impl ResourceIndexStageExecutionMode {
    #[must_use]
    pub const fn is_legacy_compatibility(self) -> bool {
        matches!(self, Self::LegacyMonolith)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexStageState {
    pub execution_mode: ResourceIndexStageExecutionMode,
    pub fact_snapshot: Option<ResourceIndexFactSnapshot>,
    /// Shallow boundary decisions that require a human structure action.
    /// Historical documents and fully resolved boundaries omit this list.
    pub boundary_review: Vec<ResourceIndexBoundaryReviewEntry>,
    /// Atomically completed Stage 1 review rows. Historical documents omit
    /// this list; new staged writes cover every snapshot item exactly once.
    #[serde(default)]
    pub review_units: Vec<ResourceIndexFactReviewUnit>,
    pub receipts: ResourceIndexStageReceipts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexFactReviewUnitStatus {
    #[default]
    Pending,
    Reviewed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFactReviewUnit {
    /// Stable identity derived from the source fingerprint and sorted item IDs.
    pub unit_id: String,
    /// One standalone item, or every item sharing one containment relationship.
    pub item_ids: Vec<String>,
    /// User-facing relationship label only; it never participates in identity.
    pub containing_group: Option<String>,
    /// Machine grouping identity derived from the complete parent boundary path
    /// (or the standalone boundary path). Display labels must never be used as
    /// the grouping key.
    #[serde(default)]
    pub internal_group_key: String,
    /// Canonical digest of only this unit's item-scoped facts and classifications.
    pub unit_fact_sha256: String,
    pub source_fingerprint_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_generation: u64,
    pub origin_run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
    pub status: ResourceIndexFactReviewUnitStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub reviewed_at_unix_ms: Option<u64>,
}

impl ResourceIndexFactReviewUnit {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("fact_review_unit.unit_id", &self.unit_id)?;
        validate_identifier("fact_review_unit.origin_run_id", &self.origin_run_id)?;
        validate_identifier(
            "fact_review_unit.internal_group_key",
            &self.internal_group_key,
        )?;
        if self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.item_ids)
            || !valid_sha256(&self.unit_fact_sha256)
            || !valid_sha256(&self.source_fingerprint_sha256)
            || self.fact_generation == 0
            || self.completed_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_index_fact_review_unit",
                "contains an invalid item set, digest, generation, or completion time",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("fact_review_unit.item_id", item_id)?;
        }
        if let Some(group) = &self.containing_group {
            validate_boundary_text("fact_review_unit.containing_group", group, 255)?;
            if group.contains(['/', '\\']) {
                return Err(invalid(
                    "fact_review_unit.containing_group",
                    "must be a relationship label rather than a path",
                ));
            }
        }
        match (self.status, self.reviewed_at_unix_ms) {
            (ResourceIndexFactReviewUnitStatus::Pending, None) => Ok(()),
            (ResourceIndexFactReviewUnitStatus::Reviewed, Some(reviewed_at))
                if reviewed_at >= self.completed_at_unix_ms =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "fact_review_unit.reviewed_at_unix_ms",
                "must be absent while pending and not precede completion when reviewed",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexBoundaryReviewEntry {
    pub review_id: String,
    pub boundary_relative_path: String,
    pub containing_group: Option<String>,
    pub source_label: Option<String>,
    pub reason: String,
}

impl ResourceIndexBoundaryReviewEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("boundary_review.review_id", &self.review_id)?;
        validate_boundary_text(
            "boundary_review.boundary_relative_path",
            &self.boundary_relative_path,
            4_096,
        )?;
        if self.boundary_relative_path.starts_with(['/', '\\'])
            || self.boundary_relative_path.contains(':')
            || self
                .boundary_relative_path
                .split(['/', '\\'])
                .any(|component| component == "..")
        {
            return Err(invalid(
                "boundary_review.boundary_relative_path",
                "must remain relative to the resource package",
            ));
        }
        if let Some(group) = &self.containing_group {
            validate_boundary_text("boundary_review.containing_group", group, 255)?;
            if group.contains(['/', '\\']) {
                return Err(invalid(
                    "boundary_review.containing_group",
                    "must be a relationship label rather than a path",
                ));
            }
        }
        if let Some(label) = &self.source_label {
            validate_boundary_text("boundary_review.source_label", label, 255)?;
            if label.contains(['/', '\\']) {
                return Err(invalid(
                    "boundary_review.source_label",
                    "must be a boundary label rather than a path",
                ));
            }
        }
        validate_boundary_text("boundary_review.reason", &self.reason, 1_024)
    }
}

impl ResourceIndexStageState {
    #[must_use]
    pub fn can_enter_classification_stage(&self) -> bool {
        matches!(
            self.execution_mode,
            ResourceIndexStageExecutionMode::Automatic
                | ResourceIndexStageExecutionMode::ClassificationPipeline
        ) && self.boundary_review.is_empty()
            && self
                .fact_snapshot
                .as_ref()
                .is_some_and(ResourceIndexFactSnapshot::can_enter_classification_stage)
            && self
                .receipts
                .facts
                .as_ref()
                .is_some_and(|receipt| receipt.status == ResourceIndexStageReceiptStatus::Completed)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.boundary_review.len() > RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES
            || self
                .boundary_review
                .windows(2)
                .any(|pair| pair[0].review_id >= pair[1].review_id)
        {
            return Err(invalid(
                "resource_index_stage_state.boundary_review",
                "must be bounded, sorted, and unique",
            ));
        }
        for review in &self.boundary_review {
            review.validate()?;
        }
        if self.review_units.len() > RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS {
            return Err(invalid(
                "resource_index_stage_state.review_units",
                "exceeds the review-unit limit",
            ));
        }
        let mut unit_ids = BTreeSet::new();
        let mut internal_group_keys = BTreeSet::new();
        for unit in &self.review_units {
            unit.validate()?;
            if !unit_ids.insert(unit.unit_id.as_str())
                || !internal_group_keys.insert(unit.internal_group_key.as_str())
            {
                return Err(invalid(
                    "resource_index_stage_state.review_units",
                    "must contain unique unit and machine-group identities",
                ));
            }
        }
        if !self.review_units.is_empty() {
            let snapshot = self.fact_snapshot.as_ref().ok_or_else(|| {
                invalid(
                    "resource_index_stage_state.review_units",
                    "require a fact snapshot",
                )
            })?;
            snapshot.validate()?;
            let expected_items = snapshot.item_ids.iter().cloned().collect::<BTreeSet<_>>();
            let mut covered_items = BTreeSet::new();
            for unit in &self.review_units {
                if unit.source_fingerprint_sha256 != snapshot.source_fingerprint_sha256
                    || unit.fact_generation != snapshot.generation
                    || unit.unit_fact_sha256
                        != snapshot.canonical_item_subset_sha256_validated(&unit.item_ids)?
                {
                    return Err(invalid(
                        "resource_index_stage_state.review_units",
                        "must bind the current source, fact generation, and canonical unit digest",
                    ));
                }
                for item_id in &unit.item_ids {
                    if !expected_items.contains(item_id) || !covered_items.insert(item_id.clone()) {
                        return Err(invalid(
                            "resource_index_stage_state.review_units",
                            "must not contain foreign or duplicate item coverage",
                        ));
                    }
                }
            }
            if covered_items != expected_items {
                return Err(invalid(
                    "resource_index_stage_state.review_units",
                    "must cover every fact snapshot item exactly once",
                ));
            }
        }
        if self.execution_mode.is_legacy_compatibility() {
            let Some(snapshot) = &self.fact_snapshot else {
                if !self.boundary_review.is_empty()
                    || !self.review_units.is_empty()
                    || self.receipts != ResourceIndexStageReceipts::default()
                {
                    return Err(invalid(
                        "resource_index_stage_state",
                        "empty legacy compatibility cannot claim receipts",
                    ));
                }
                return Ok(());
            };
            snapshot.validate()?;
            if snapshot.generation != 1
                || !self.boundary_review.is_empty()
                || !self.review_units.is_empty()
                || !snapshot.is_terminal()
                || !snapshot.script_values.is_empty()
                || !snapshot.human_overrides.is_empty()
                || snapshot.generated_values.iter().any(|fact| {
                    fact.provenance.kind != ResourceIndexFactProvenanceKind::LegacyImport
                })
                || snapshot.classifications.iter().any(|classification| {
                    classification.generated.provenance.kind
                        != ResourceIndexFactProvenanceKind::LegacyImport
                        || classification.generated.status != ResourceIndexFieldValueStatus::Unknown
                        || classification.human_override.is_some()
                })
                || !self.receipts.knowledge.is_empty()
            {
                return Err(invalid(
                    "resource_index_stage_state",
                    "legacy normalization must contain codec-only terminal provenance",
                ));
            }
            let snapshot_sha256 = snapshot.canonical_sha256()?;
            let Some(facts) = &self.receipts.facts else {
                return Err(invalid(
                    "resource_index_stage_state",
                    "legacy normalization requires its codec facts receipt",
                ));
            };
            facts.validate()?;
            if facts.status != ResourceIndexStageReceiptStatus::Completed
                || facts.fact_snapshot_revision != snapshot.revision
                || facts.fact_snapshot_sha256 != snapshot_sha256
                || self.receipts.classifications.len() != 1
            {
                return Err(invalid(
                    "resource_index_stage_state",
                    "legacy facts receipt must bind the canonical snapshot",
                ));
            }
            let classification = &self.receipts.classifications[0];
            classification.validate()?;
            if classification.status != ResourceIndexStageReceiptStatus::Completed
                || classification.run_id != facts.run_id
                || classification.completed_at_unix_ms != facts.completed_at_unix_ms
                || classification.fact_snapshot_revision != snapshot.revision
                || classification.fact_snapshot_sha256 != snapshot_sha256
                || !classification_receipts_cover_items(
                    &self.receipts.classifications,
                    &snapshot.item_ids,
                )
            {
                return Err(invalid(
                    "resource_index_stage_state",
                    "legacy classification receipt must be the codec's exact full-cover companion",
                ));
            }
            return Ok(());
        }
        let snapshot = self.fact_snapshot.as_ref().ok_or_else(|| {
            invalid(
                "resource_index_stage_state",
                "staged execution requires a fact snapshot",
            )
        })?;
        snapshot.validate()?;
        if !self.boundary_review.is_empty() && !snapshot.requires_review {
            return Err(invalid(
                "resource_index_stage_state.boundary_review",
                "requires the mandatory fact-review gate",
            ));
        }
        let contains_legacy_import = snapshot
            .generated_values
            .iter()
            .any(|fact| fact.provenance.kind == ResourceIndexFactProvenanceKind::LegacyImport)
            || snapshot.classifications.iter().any(|classification| {
                classification.generated.provenance.kind
                    == ResourceIndexFactProvenanceKind::LegacyImport
            });
        if contains_legacy_import
            && (self.review_units.is_empty()
                || self.review_units.iter().any(|unit| {
                    unit.status != ResourceIndexFactReviewUnitStatus::Reviewed
                        || unit.reviewed_at_unix_ms.is_none()
                }))
        {
            return Err(invalid(
                "resource_index_stage_state",
                "legacy-import facts may survive migration only behind complete reviewed units",
            ));
        }
        self.receipts.validate_for_mode(snapshot)?;
        match self.execution_mode {
            ResourceIndexStageExecutionMode::FactsOnly => {
                if !self.receipts.classifications.is_empty() || !self.receipts.knowledge.is_empty()
                {
                    return Err(invalid(
                        "resource_index_stage_state",
                        "facts-only execution cannot claim downstream receipts",
                    ));
                }
            }
            ResourceIndexStageExecutionMode::ClassificationPipeline => {
                if self.receipts.facts.as_ref().is_none_or(|receipt| {
                    receipt.status != ResourceIndexStageReceiptStatus::Completed
                }) || !snapshot.can_enter_classification_stage()
                    || !self.receipts.knowledge.is_empty()
                {
                    return Err(invalid(
                        "resource_index_stage_state",
                        "classification execution requires completed resolved facts and cannot claim knowledge receipts",
                    ));
                }
            }
            ResourceIndexStageExecutionMode::Automatic => {}
            ResourceIndexStageExecutionMode::LegacyMonolith => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexFactOverridePatch {
    pub item_id: Option<String>,
    pub field_id: String,
    /// `None` removes only the human override and reveals the unchanged
    /// generated value. Script facts are never valid patch targets.
    pub replacement: Option<ResourceIndexFieldValue>,
    pub provenance: ResourceIndexFactProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexClassificationOverridePatch {
    pub item_id: String,
    /// `None` removes only the human choice and restores the generated value.
    pub replacement: Option<ResourceIndexClassificationValue>,
    pub provenance: ResourceIndexFactProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexItemInstructionPatch {
    pub item_id: String,
    /// User-authored guidance for this item only. It is persisted on the item
    /// and inserted after protected prompt rules on the next AI run.
    pub indexing_note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexFactPatchRequest {
    pub entry_id: String,
    pub precondition: RevisionedWritePrecondition,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_document_revision: u64,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    #[serde(default)]
    pub field_overrides: Vec<ResourceIndexFactOverridePatch>,
    #[serde(default)]
    pub classification_overrides: Vec<ResourceIndexClassificationOverridePatch>,
    #[serde(default)]
    pub item_instruction_updates: Vec<ResourceIndexItemInstructionPatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexFactPatchDisposition {
    Applied,
    RevisionConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexFactPatchResult {
    pub disposition: ResourceIndexFactPatchDisposition,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub document_revision: u64,
    #[serde(default)]
    pub snapshot: Option<ResourceIndexFactSnapshot>,
    #[serde(default)]
    pub conflict: Option<RevisionedWriteConflict>,
}

/// Knowledge execution consumes published earlier-stage identities only. The
/// payload remains intentionally narrow until knowledge pipelines are built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexKnowledgeStageInput {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub fact_snapshot_revision: u64,
    pub fact_snapshot_sha256: String,
    /// Minimal immutable item identity needed to validate item-scoped output
    /// artifacts without copying the complete fact snapshot into Stage 3.
    pub fact_snapshot_item_ids: Vec<String>,
    /// Published Stage 2 receipts are carried alongside their compatibility
    /// ID projection so this input can prove that every upstream execution
    /// completed against the same fact snapshot.
    pub classification_receipts: Vec<ResourceIndexClassificationReceipt>,
    pub classification_receipt_ids: Vec<String>,
    pub artifact_refs: Vec<ResourceIndexArtifactRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ResourceIndexKnowledgeStageOutput {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub artifact_refs: Vec<ResourceIndexArtifactRef>,
    pub receipt: ResourceIndexKnowledgeReceipt,
}

impl ResourceIndexFieldValue {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_field_value.field_id", &self.field_id)?;
        if self.values.len() > RESOURCE_INDEX_FACT_MAX_VALUES
            || self.evidence_urls.len() > RESOURCE_INDEX_FACT_MAX_EVIDENCE_URLS
            || !is_sorted_unique(&self.evidence_urls)
            || self
                .evidence_urls
                .iter()
                .any(|url| validate_web_url(url).is_err())
        {
            return Err(invalid(
                "resource_index_field_value",
                "contains unbounded values or evidence",
            ));
        }
        match self.status {
            ResourceIndexFieldValueStatus::Known => {
                if self.values.is_empty() || self.values.iter().any(contains_unknown_ui_placeholder)
                {
                    return Err(invalid(
                        "resource_index_field_value.values",
                        "known facts require real values, not presentation placeholders",
                    ));
                }
            }
            ResourceIndexFieldValueStatus::NotAvailable => {
                if !self.values.is_empty() {
                    return Err(invalid(
                        "resource_index_field_value.status",
                        "not_available facts cannot carry values",
                    ));
                }
            }
            ResourceIndexFieldValueStatus::Unknown
            | ResourceIndexFieldValueStatus::Conflict
            | ResourceIndexFieldValueStatus::NeedsConfirmation => {
                if !self.values.is_empty() {
                    return Err(invalid(
                        "resource_index_field_value.values",
                        "non-known facts cannot carry values",
                    ));
                }
            }
        }
        if serde_json::to_vec(&self.values).map_or(true, |encoded| encoded.len() > 65_536) {
            return Err(invalid(
                "resource_index_field_value.values",
                "exceed the encoded value limit",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexFactProvenance {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("fact_provenance.producer_id", &self.producer_id)?;
        if let Some(run_id) = &self.run_id {
            validate_identifier("fact_provenance.run_id", run_id)?;
        }
        if self
            .model_ref
            .as_ref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 255)
            || self.source_urls.len() > RESOURCE_INDEX_FACT_MAX_EVIDENCE_URLS
            || !is_sorted_unique(&self.source_urls)
            || self
                .source_urls
                .iter()
                .any(|url| validate_web_url(url).is_err())
            || self.recorded_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_index_fact_provenance",
                "contains invalid producer, source, or timestamp data",
            ));
        }
        match self.kind {
            ResourceIndexFactProvenanceKind::ModelGenerated => {
                if self.run_id.is_none() || self.model_ref.is_none() {
                    return Err(invalid(
                        "resource_index_fact_provenance",
                        "model generation requires a run and model reference",
                    ));
                }
            }
            ResourceIndexFactProvenanceKind::Script
            | ResourceIndexFactProvenanceKind::ReviewPending
            | ResourceIndexFactProvenanceKind::LegacyImport => {
                if self.model_ref.is_some() {
                    return Err(invalid(
                        "resource_index_fact_provenance.model_ref",
                        "is only valid for model-generated facts",
                    ));
                }
                if !self.source_urls.is_empty() {
                    return Err(invalid(
                        "resource_index_fact_provenance.source_urls",
                        "script, pending-review, and legacy facts cannot claim network evidence",
                    ));
                }
                if self.kind == ResourceIndexFactProvenanceKind::ReviewPending
                    && self.run_id.is_some()
                {
                    return Err(invalid(
                        "resource_index_fact_provenance.run_id",
                        "pending review cannot claim a model run",
                    ));
                }
            }
            ResourceIndexFactProvenanceKind::HumanOverride => {
                if self.model_ref.is_some() {
                    return Err(invalid(
                        "resource_index_fact_provenance.model_ref",
                        "is only valid for model-generated facts",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl ResourceIndexFactKey {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(item_id) = &self.item_id {
            validate_identifier("resource_index_fact_key.item_id", item_id)?;
        }
        validate_identifier("resource_index_fact_key.field_id", &self.field_id)
    }
}

impl ResourceIndexClassificationValue {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.provenance.validate()?;
        if self
            .confidence_basis_points
            .is_some_and(|confidence| confidence > 10_000)
            || self
                .rationale
                .as_ref()
                .is_some_and(|value| value.trim().is_empty() || value.len() > 2_048)
        {
            return Err(invalid(
                "resource_index_classification",
                "contains invalid confidence or rationale",
            ));
        }
        match self.status {
            ResourceIndexFieldValueStatus::Known => {
                let classification_id = self.classification_id.as_ref().ok_or_else(|| {
                    invalid(
                        "resource_index_classification.classification_id",
                        "is required for a known classification",
                    )
                })?;
                validate_identifier(
                    "resource_index_classification.classification_id",
                    classification_id,
                )
            }
            ResourceIndexFieldValueStatus::NotAvailable => Err(invalid(
                "resource_index_classification.status",
                "not_available is valid only for factual fields",
            )),
            ResourceIndexFieldValueStatus::Unknown
            | ResourceIndexFieldValueStatus::Conflict
            | ResourceIndexFieldValueStatus::NeedsConfirmation => {
                if self.classification_id.is_some() {
                    return Err(invalid(
                        "resource_index_classification",
                        "non-known classification cannot claim an identity",
                    ));
                }
                Ok(())
            }
        }
    }
}

impl ResourceIndexClassificationFact {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("classification_fact.item_id", &self.item_id)?;
        self.generated.validate()?;
        if !matches!(
            self.generated.provenance.kind,
            ResourceIndexFactProvenanceKind::ModelGenerated
                | ResourceIndexFactProvenanceKind::ReviewPending
                | ResourceIndexFactProvenanceKind::LegacyImport
        ) {
            return Err(invalid(
                "classification_fact.generated",
                "must retain generated provenance",
            ));
        }
        if let Some(human_override) = &self.human_override {
            human_override.validate()?;
            if human_override.status == ResourceIndexFieldValueStatus::NeedsConfirmation
                || human_override.provenance.kind != ResourceIndexFactProvenanceKind::HumanOverride
            {
                return Err(invalid(
                    "classification_fact.human_override",
                    "must be terminal and retain human provenance",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexStageReceipts {
    pub fn validate(
        &self,
        snapshot: &ResourceIndexFactSnapshot,
    ) -> Result<(), ContractValidationError> {
        self.validate_for_mode(snapshot)
    }

    fn validate_for_mode(
        &self,
        snapshot: &ResourceIndexFactSnapshot,
    ) -> Result<(), ContractValidationError> {
        if self.classifications.len() > RESOURCE_INDEX_STAGE_MAX_RECEIPTS
            || self.knowledge.len() > RESOURCE_INDEX_STAGE_MAX_RECEIPTS
            || !receipts_are_sorted(&self.classifications, |receipt| &receipt.receipt_id)
            || !receipts_are_sorted(&self.knowledge, |receipt| &receipt.receipt_id)
        {
            return Err(invalid(
                "resource_index_stage_receipts",
                "must be bounded, sorted, and unique",
            ));
        }
        let snapshot_sha256 = snapshot.canonical_sha256()?;
        if let Some(facts) = &self.facts {
            facts.validate()?;
            if facts.fact_snapshot_revision != snapshot.revision
                || facts.fact_snapshot_sha256 != snapshot_sha256
                || facts.status == ResourceIndexStageReceiptStatus::Completed
                    && !snapshot.is_terminal()
            {
                return Err(invalid(
                    "resource_index_facts_receipt",
                    "must reference the canonical current fact snapshot and be terminal when completed",
                ));
            }
        }
        if !self.classifications.is_empty()
            && (self
                .facts
                .as_ref()
                .is_none_or(|receipt| receipt.status != ResourceIndexStageReceiptStatus::Completed)
                || !snapshot.can_enter_classification_stage())
        {
            return Err(invalid(
                "resource_index_classification_receipts",
                "require a completed and routable fact stage",
            ));
        }
        for receipt in &self.classifications {
            receipt.validate()?;
            if receipt.fact_snapshot_revision != snapshot.revision
                || receipt.fact_snapshot_sha256 != snapshot_sha256
            {
                return Err(invalid(
                    "resource_index_classification_receipt",
                    "must reference the current fact snapshot",
                ));
            }
        }
        if !classification_receipts_are_disjoint_subset(&self.classifications, &snapshot.item_ids) {
            return Err(invalid(
                "resource_index_classification_receipts",
                "must contain disjoint item sets drawn from the fact snapshot",
            ));
        }
        let classification_stage_completed = !self.classifications.is_empty()
            && self
                .classifications
                .iter()
                .all(|receipt| receipt.status == ResourceIndexStageReceiptStatus::Completed);
        if classification_stage_completed
            && !classification_receipts_cover_items(&self.classifications, &snapshot.item_ids)
        {
            return Err(invalid(
                "resource_index_classification_receipts",
                "completed classification receipts must cover every snapshot item exactly once",
            ));
        }
        let classifications_by_id = self
            .classifications
            .iter()
            .map(|receipt| (receipt.receipt_id.as_str(), receipt))
            .collect::<BTreeMap<_, _>>();
        if !self.knowledge.is_empty() && !classification_stage_completed {
            return Err(invalid(
                "resource_index_knowledge_receipts",
                "require a completed classification stage",
            ));
        }
        for receipt in &self.knowledge {
            receipt.validate()?;
            if receipt.fact_snapshot_revision != snapshot.revision
                || receipt.fact_snapshot_sha256 != snapshot_sha256
                || receipt.classification_receipt_ids.iter().any(|receipt_id| {
                    classifications_by_id
                        .get(receipt_id.as_str())
                        .is_none_or(|classification| {
                            classification.status != ResourceIndexStageReceiptStatus::Completed
                        })
                })
            {
                return Err(invalid(
                    "resource_index_knowledge_receipt",
                    "must reference the current snapshot and completed classification receipts",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexFactsReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_receipt_common(
            &self.receipt_id,
            &self.run_id,
            self.fact_snapshot_revision,
            &self.fact_snapshot_sha256,
            self.completed_at_unix_ms,
        )
    }
}

impl ResourceIndexClassificationReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_receipt_common(
            &self.receipt_id,
            &self.run_id,
            self.fact_snapshot_revision,
            &self.fact_snapshot_sha256,
            self.completed_at_unix_ms,
        )?;
        validate_identifier("classification_receipt.pipeline_id", &self.pipeline_id)?;
        if self.pipeline_version == 0
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.item_ids)
        {
            return Err(invalid(
                "resource_index_classification_receipt",
                "contains an invalid pipeline or item set",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("classification_receipt.item_id", item_id)?;
        }
        Ok(())
    }
}

impl ResourceIndexKnowledgeReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_receipt_common(
            &self.receipt_id,
            &self.run_id,
            self.fact_snapshot_revision,
            &self.fact_snapshot_sha256,
            self.completed_at_unix_ms,
        )?;
        validate_identifier("knowledge_receipt.pipeline_id", &self.pipeline_id)?;
        if self.pipeline_version == 0
            || self.classification_receipt_ids.is_empty()
            || self.classification_receipt_ids.len() > RESOURCE_INDEX_STAGE_MAX_RECEIPTS
            || !is_sorted_unique(&self.classification_receipt_ids)
        {
            return Err(invalid(
                "resource_index_knowledge_receipt",
                "contains invalid earlier-stage receipt references",
            ));
        }
        for receipt_id in &self.classification_receipt_ids {
            validate_identifier("knowledge_receipt.classification_receipt_id", receipt_id)?;
        }
        Ok(())
    }
}

impl ResourceIndexFactPatchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_fact_patch.entry_id", &self.entry_id)?;
        self.precondition.validate()?;
        if self.precondition.target_type != RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID
            || self.precondition.target_id != self.entry_id
            || self.precondition.expected_revision == 0
            || self.precondition.expected_revision == u64::MAX
            || self.expected_document_revision == 0
            || self.expected_document_revision == u64::MAX
            || self.expected_generation == 0
            || self.field_overrides.is_empty()
                && self.classification_overrides.is_empty()
                && self.item_instruction_updates.is_empty()
            || self.field_overrides.len()
                + self.classification_overrides.len()
                + self.item_instruction_updates.len()
                > RESOURCE_INDEX_FACT_MAX_PATCHES
            || !patches_are_sorted(&self.field_overrides)
            || !classification_patches_are_sorted(&self.classification_overrides)
            || !instruction_patches_are_sorted(&self.item_instruction_updates)
        {
            return Err(invalid(
                "resource_index_fact_patch",
                "must bind one ordered non-empty revisioned patch",
            ));
        }
        for patch in &self.field_overrides {
            patch.validate()?;
        }
        for patch in &self.classification_overrides {
            patch.validate()?;
        }
        for patch in &self.item_instruction_updates {
            patch.validate()?;
        }
        Ok(())
    }
}

impl ResourceIndexFactOverridePatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(item_id) = &self.item_id {
            validate_identifier("fact_override_patch.item_id", item_id)?;
        }
        validate_identifier("fact_override_patch.field_id", &self.field_id)?;
        self.provenance.validate()?;
        if self.provenance.kind != ResourceIndexFactProvenanceKind::HumanOverride {
            return Err(invalid(
                "fact_override_patch.provenance",
                "must identify a human override",
            ));
        }
        if let Some(replacement) = &self.replacement {
            replacement.validate()?;
            if replacement.field_id != self.field_id
                || replacement.status == ResourceIndexFieldValueStatus::NeedsConfirmation
            {
                return Err(invalid(
                    "fact_override_patch.replacement",
                    "must target the declared field with a terminal human decision",
                ));
            }
            validate_fact_evidence_provenance(
                "fact_override_patch.replacement",
                replacement,
                &self.provenance,
            )?;
        }
        Ok(())
    }
}

impl ResourceIndexClassificationOverridePatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("classification_override_patch.item_id", &self.item_id)?;
        self.provenance.validate()?;
        if self.provenance.kind != ResourceIndexFactProvenanceKind::HumanOverride {
            return Err(invalid(
                "classification_override_patch.provenance",
                "must identify a human override",
            ));
        }
        if let Some(replacement) = &self.replacement {
            replacement.validate()?;
            if replacement.status == ResourceIndexFieldValueStatus::NeedsConfirmation
                || replacement.provenance.kind != ResourceIndexFactProvenanceKind::HumanOverride
                || replacement.provenance != self.provenance
            {
                return Err(invalid(
                    "classification_override_patch.replacement",
                    "must be terminal and retain the exact patch human provenance",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexItemInstructionPatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("item_instruction_patch.item_id", &self.item_id)?;
        if self.indexing_note.len() > 64 * 1_024 || self.indexing_note.contains('\0') {
            return Err(invalid(
                "item_instruction_patch.indexing_note",
                "must be a bounded user instruction",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexFactPatchResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.document_revision == 0 {
            return Err(invalid(
                "resource_index_fact_patch_result.document_revision",
                "must be positive",
            ));
        }
        match self.disposition {
            ResourceIndexFactPatchDisposition::Applied => {
                let snapshot = self.snapshot.as_ref().ok_or_else(|| {
                    invalid(
                        "resource_index_fact_patch_result",
                        "an applied result requires the new snapshot",
                    )
                })?;
                if self.conflict.is_some() {
                    return Err(invalid(
                        "resource_index_fact_patch_result",
                        "an applied result cannot contain a conflict",
                    ));
                }
                snapshot.validate()
            }
            ResourceIndexFactPatchDisposition::RevisionConflict => {
                let conflict = self.conflict.as_ref().ok_or_else(|| {
                    invalid(
                        "resource_index_fact_patch_result",
                        "a conflict result requires conflict details",
                    )
                })?;
                if self.snapshot.is_some()
                    || conflict.kind != RevisionedWriteConflictKind::RevisionChanged
                    || conflict.precondition.target_type != RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID
                {
                    return Err(invalid(
                        "resource_index_fact_patch_result",
                        "must expose only a fact-snapshot revision conflict",
                    ));
                }
                conflict.validate()
            }
        }
    }

    pub fn validate_against(
        &self,
        request: &ResourceIndexFactPatchRequest,
    ) -> Result<(), ContractValidationError> {
        request.validate()?;
        self.validate()?;
        if self.disposition == ResourceIndexFactPatchDisposition::Applied {
            let next_fact_revision = request
                .precondition
                .expected_revision
                .checked_add(1)
                .ok_or_else(|| {
                    invalid(
                        "resource_index_fact_patch_result",
                        "fact revision cannot overflow",
                    )
                })?;
            let next_document_revision = request
                .expected_document_revision
                .checked_add(1)
                .ok_or_else(|| {
                    invalid(
                        "resource_index_fact_patch_result",
                        "document revision cannot overflow",
                    )
                })?;
            let Some(snapshot) = self.snapshot.as_ref() else {
                return Err(invalid(
                    "resource_index_fact_patch_result",
                    "an applied result requires the new snapshot",
                ));
            };
            if snapshot.revision != next_fact_revision
                || snapshot.generation != request.expected_generation
                || self.document_revision != next_document_revision
            {
                return Err(invalid(
                    "resource_index_fact_patch_result",
                    "human CAS must increment revisions without changing generation",
                ));
            }
        } else if self
            .conflict
            .as_ref()
            .is_none_or(|conflict| conflict.precondition != request.precondition)
        {
            return Err(invalid(
                "resource_index_fact_patch_result",
                "revision conflict must bind the originating request",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexKnowledgeStageInput {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0
            || self.fact_snapshot_revision == 0
            || !valid_sha256(&self.fact_snapshot_sha256)
            || self.fact_snapshot_item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || !is_sorted_unique(&self.fact_snapshot_item_ids)
            || self.classification_receipts.is_empty()
            || self.classification_receipts.len() > RESOURCE_INDEX_STAGE_MAX_RECEIPTS
            || !receipts_are_sorted(&self.classification_receipts, |receipt| &receipt.receipt_id)
            || self.classification_receipt_ids.is_empty()
            || self.classification_receipt_ids.len() > RESOURCE_INDEX_STAGE_MAX_RECEIPTS
            || !is_sorted_unique(&self.classification_receipt_ids)
        {
            return Err(invalid(
                "resource_index_knowledge_stage_input",
                "must reference bounded published earlier-stage inputs",
            ));
        }
        for item_id in &self.fact_snapshot_item_ids {
            validate_identifier("knowledge_stage_input.item_id", item_id)?;
        }
        for receipt in &self.classification_receipts {
            receipt.validate()?;
            if receipt.status != ResourceIndexStageReceiptStatus::Completed
                || receipt.fact_snapshot_revision != self.fact_snapshot_revision
                || receipt.fact_snapshot_sha256 != self.fact_snapshot_sha256
            {
                return Err(invalid(
                    "resource_index_knowledge_stage_input",
                    "must contain only completed receipts for its exact fact snapshot",
                ));
            }
        }
        let completed_receipt_ids = self
            .classification_receipts
            .iter()
            .map(|receipt| receipt.receipt_id.as_str())
            .collect::<Vec<_>>();
        if completed_receipt_ids
            != self
                .classification_receipt_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
            || !classification_receipts_are_disjoint_subset(
                &self.classification_receipts,
                &self.fact_snapshot_item_ids,
            )
            || !classification_receipts_cover_items(
                &self.classification_receipts,
                &self.fact_snapshot_item_ids,
            )
        {
            return Err(invalid(
                "resource_index_knowledge_stage_input",
                "receipt identities and item coverage must exactly match the fact snapshot",
            ));
        }
        for receipt_id in &self.classification_receipt_ids {
            validate_identifier("knowledge_stage_input.receipt_id", receipt_id)?;
        }
        validate_resource_index_artifact_refs(&self.artifact_refs)?;
        validate_artifact_item_scopes(
            "resource_index_knowledge_stage_input.artifact_refs",
            &self.artifact_refs,
            &self.fact_snapshot_item_ids,
        )
    }
}

impl ResourceIndexKnowledgeStageOutput {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 {
            return Err(invalid(
                "resource_index_knowledge_stage_output",
                "must identify a resource",
            ));
        }
        validate_resource_index_artifact_refs(&self.artifact_refs)?;
        self.receipt.validate()?;
        if self.receipt.status != ResourceIndexStageReceiptStatus::Completed
            && !self.artifact_refs.is_empty()
        {
            return Err(invalid(
                "resource_index_knowledge_stage_output.artifact_refs",
                "only a completed output may publish artifacts",
            ));
        }
        Ok(())
    }

    pub fn validate_against(
        &self,
        input: &ResourceIndexKnowledgeStageInput,
    ) -> Result<(), ContractValidationError> {
        input.validate()?;
        self.validate()?;
        if self.resource_id != input.resource_id
            || self.receipt.fact_snapshot_revision != input.fact_snapshot_revision
            || self.receipt.fact_snapshot_sha256 != input.fact_snapshot_sha256
            || self.receipt.classification_receipt_ids != input.classification_receipt_ids
        {
            return Err(invalid(
                "resource_index_knowledge_stage_output",
                "must bind the exact resource and published upstream identities",
            ));
        }
        validate_artifact_item_scopes(
            "resource_index_knowledge_stage_output.artifact_refs",
            &self.artifact_refs,
            &input.fact_snapshot_item_ids,
        )
    }
}

trait FactLayerEntry {
    fn item_id(&self) -> Option<&String>;
    fn value(&self) -> &ResourceIndexFieldValue;
    fn provenance(&self) -> &ResourceIndexFactProvenance;
}

impl FactLayerEntry for ResourceIndexScriptFactValue {
    fn item_id(&self) -> Option<&String> {
        self.item_id.as_ref()
    }

    fn value(&self) -> &ResourceIndexFieldValue {
        &self.value
    }

    fn provenance(&self) -> &ResourceIndexFactProvenance {
        &self.provenance
    }
}

impl FactLayerEntry for ResourceIndexGeneratedFactValue {
    fn item_id(&self) -> Option<&String> {
        self.item_id.as_ref()
    }

    fn value(&self) -> &ResourceIndexFieldValue {
        &self.value
    }

    fn provenance(&self) -> &ResourceIndexFactProvenance {
        &self.provenance
    }
}

impl FactLayerEntry for ResourceIndexHumanFactOverride {
    fn item_id(&self) -> Option<&String> {
        self.item_id.as_ref()
    }

    fn value(&self) -> &ResourceIndexFieldValue {
        &self.value
    }

    fn provenance(&self) -> &ResourceIndexFactProvenance {
        &self.provenance
    }
}

fn validate_fact_layer<T: FactLayerEntry>(
    field: &'static str,
    facts: &[T],
    item_ids: &[String],
    provenance_kind: ResourceIndexFactProvenanceKind,
) -> Result<(), ContractValidationError> {
    if facts.len() > RESOURCE_INDEX_FACT_MAX_ENTRIES
        || facts.windows(2).any(|pair| {
            fact_key(pair[0].item_id(), pair[0].value())
                >= fact_key(pair[1].item_id(), pair[1].value())
        })
    {
        return Err(invalid(field, "must be bounded, sorted, and unique"));
    }
    for fact in facts {
        validate_item_membership(fact.item_id(), item_ids)?;
        fact.value().validate()?;
        fact.provenance().validate()?;
        if fact.provenance().kind != provenance_kind
            && !(provenance_kind == ResourceIndexFactProvenanceKind::ModelGenerated
                && matches!(
                    fact.provenance().kind,
                    ResourceIndexFactProvenanceKind::ReviewPending
                        | ResourceIndexFactProvenanceKind::LegacyImport
                ))
        {
            return Err(invalid(field, "contains the wrong provenance layer"));
        }
        if provenance_kind == ResourceIndexFactProvenanceKind::HumanOverride
            && fact.value().status == ResourceIndexFieldValueStatus::NeedsConfirmation
        {
            return Err(invalid(
                field,
                "human overrides must contain a terminal decision",
            ));
        }
        validate_fact_evidence_provenance(field, fact.value(), fact.provenance())?;
    }
    Ok(())
}

fn validate_fact_evidence_provenance(
    field: &'static str,
    value: &ResourceIndexFieldValue,
    provenance: &ResourceIndexFactProvenance,
) -> Result<(), ContractValidationError> {
    match provenance.kind {
        ResourceIndexFactProvenanceKind::ModelGenerated
        | ResourceIndexFactProvenanceKind::HumanOverride => {
            if value.evidence_urls != provenance.source_urls {
                return Err(invalid(
                    field,
                    "field evidence must exactly match its model or human provenance sources",
                ));
            }
        }
        ResourceIndexFactProvenanceKind::Script
        | ResourceIndexFactProvenanceKind::ReviewPending
        | ResourceIndexFactProvenanceKind::LegacyImport => {
            if !value.evidence_urls.is_empty() || !provenance.source_urls.is_empty() {
                return Err(invalid(
                    field,
                    "script, pending-review, and legacy facts cannot carry network evidence",
                ));
            }
        }
    }
    Ok(())
}

fn validate_artifact_item_scopes(
    field: &'static str,
    artifact_refs: &[ResourceIndexArtifactRef],
    item_ids: &[String],
) -> Result<(), ContractValidationError> {
    if artifact_refs.iter().any(|reference| {
        reference
            .item_id
            .as_ref()
            .is_some_and(|item_id| item_ids.binary_search(item_id).is_err())
    }) {
        return Err(invalid(field, "must reference a fact snapshot item"));
    }
    Ok(())
}

fn validate_item_membership(
    item_id: Option<&String>,
    item_ids: &[String],
) -> Result<(), ContractValidationError> {
    if let Some(item_id) = item_id {
        validate_identifier("resource_index_fact.item_id", item_id)?;
        if item_ids.binary_search(item_id).is_err() {
            return Err(invalid(
                "resource_index_fact.item_id",
                "must reference a snapshot item",
            ));
        }
    }
    Ok(())
}

fn fact_key(item_id: Option<&String>, value: &ResourceIndexFieldValue) -> ResourceIndexFactKey {
    ResourceIndexFactKey {
        item_id: item_id.cloned(),
        field_id: value.field_id.clone(),
    }
}

fn validate_receipt_common(
    receipt_id: &str,
    run_id: &str,
    fact_snapshot_revision: u64,
    fact_snapshot_sha256: &str,
    completed_at_unix_ms: u64,
) -> Result<(), ContractValidationError> {
    validate_identifier("resource_index_stage_receipt.receipt_id", receipt_id)?;
    validate_identifier("resource_index_stage_receipt.run_id", run_id)?;
    if fact_snapshot_revision == 0
        || !valid_sha256(fact_snapshot_sha256)
        || completed_at_unix_ms == 0
    {
        return Err(invalid(
            "resource_index_stage_receipt",
            "contains an invalid fact snapshot or completion time",
        ));
    }
    Ok(())
}

fn receipts_are_sorted<T>(receipts: &[T], receipt_id: impl Fn(&T) -> &String) -> bool {
    receipts
        .windows(2)
        .all(|pair| receipt_id(&pair[0]) < receipt_id(&pair[1]))
}

fn patches_are_sorted(patches: &[ResourceIndexFactOverridePatch]) -> bool {
    patches
        .windows(2)
        .all(|pair| (&pair[0].item_id, &pair[0].field_id) < (&pair[1].item_id, &pair[1].field_id))
}

fn classification_patches_are_sorted(patches: &[ResourceIndexClassificationOverridePatch]) -> bool {
    patches
        .windows(2)
        .all(|pair| pair[0].item_id < pair[1].item_id)
}

fn instruction_patches_are_sorted(patches: &[ResourceIndexItemInstructionPatch]) -> bool {
    patches
        .windows(2)
        .all(|pair| pair[0].item_id < pair[1].item_id)
}

fn classification_receipts_cover_items(
    receipts: &[ResourceIndexClassificationReceipt],
    item_ids: &[String],
) -> bool {
    let mut covered = BTreeSet::new();
    for item_id in receipts.iter().flat_map(|receipt| &receipt.item_ids) {
        if !covered.insert(item_id.as_str()) {
            return false;
        }
    }
    covered == item_ids.iter().map(String::as_str).collect::<BTreeSet<_>>()
}

fn classification_receipts_are_disjoint_subset(
    receipts: &[ResourceIndexClassificationReceipt],
    item_ids: &[String],
) -> bool {
    let expected = item_ids.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let mut covered = BTreeSet::new();
    receipts
        .iter()
        .flat_map(|receipt| &receipt.item_ids)
        .all(|item_id| expected.contains(item_id.as_str()) && covered.insert(item_id.as_str()))
}

fn contains_unknown_ui_placeholder(value: &Value) -> bool {
    match value {
        Value::String(value) => value.trim() == "暂无",
        Value::Array(values) => values.iter().any(contains_unknown_ui_placeholder),
        Value::Object(values) => values.values().any(contains_unknown_ui_placeholder),
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
    }
}

fn validate_web_url(value: &str) -> Result<(), ContractValidationError> {
    if value.len() > 4_096
        || value.contains(char::is_whitespace)
        || !(value.starts_with("https://") || value.starts_with("http://"))
    {
        return Err(invalid(
            "resource_index_fact.evidence_url",
            "must be a bounded HTTP(S) URL",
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

fn sha256_hex(bytes: &[u8]) -> String {
    const INITIAL: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    const ROUND: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn compress(state: &mut [u32; 8], block: &[u8]) {
        let mut schedule = [0_u32; 64];
        for (index, word) in block.chunks_exact(4).take(16).enumerate() {
            schedule[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let left = schedule[index - 15];
            let right = schedule[index - 2];
            let sigma0 = left.rotate_right(7) ^ left.rotate_right(18) ^ (left >> 3);
            let sigma1 = right.rotate_right(17) ^ right.rotate_right(19) ^ (right >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(sigma0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(sigma1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for index in 0..64 {
            let choice = (e & f) ^ (!e & g);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let first = h
                .wrapping_add(sum1)
                .wrapping_add(choice)
                .wrapping_add(ROUND[index])
                .wrapping_add(schedule[index]);
            let second = sum0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(first);
            d = c;
            c = b;
            b = a;
            a = first.wrapping_add(second);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }

    let mut state = INITIAL;
    let mut blocks = bytes.chunks_exact(64);
    for block in &mut blocks {
        compress(&mut state, block);
    }
    let tail = blocks.remainder();
    let mut final_blocks = [0_u8; 128];
    final_blocks[..tail.len()].copy_from_slice(tail);
    final_blocks[tail.len()] = 0x80;
    let final_size = if tail.len() < 56 { 64 } else { 128 };
    let bit_length = (bytes.len() as u64).wrapping_mul(8);
    final_blocks[final_size - 8..final_size].copy_from_slice(&bit_length.to_be_bytes());
    for block in final_blocks[..final_size].chunks_exact(64) {
        compress(&mut state, block);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(64);
    for byte in state.into_iter().flat_map(u32::to_be_bytes) {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn is_sorted_unique<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn validate_boundary_text(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max_bytes || value.contains('\0') {
        return Err(invalid(
            field,
            "must contain bounded non-empty text without NUL bytes",
        ));
    }
    Ok(())
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ResourceIndexArtifactAvailability, ResourceIndexArtifactKind, ResourceIndexArtifactOrigin,
        RevisionedWriteResolution,
    };
    use serde_json::json;

    fn provenance(kind: ResourceIndexFactProvenanceKind) -> ResourceIndexFactProvenance {
        ResourceIndexFactProvenance {
            kind,
            producer_id: match kind {
                ResourceIndexFactProvenanceKind::Script => "resource.fact_scanner",
                ResourceIndexFactProvenanceKind::ModelGenerated => "resource.fact_model",
                ResourceIndexFactProvenanceKind::ReviewPending => "resource.boundary_review",
                ResourceIndexFactProvenanceKind::HumanOverride => "identity-local-1",
                ResourceIndexFactProvenanceKind::LegacyImport => "resource.legacy_codec",
            }
            .to_owned(),
            run_id: (kind == ResourceIndexFactProvenanceKind::ModelGenerated)
                .then(|| "run-1".to_owned()),
            model_ref: (kind == ResourceIndexFactProvenanceKind::ModelGenerated)
                .then(|| "openai/model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: 1,
        }
    }

    fn value(field_id: &str, status: ResourceIndexFieldValueStatus) -> ResourceIndexFieldValue {
        ResourceIndexFieldValue {
            field_id: field_id.to_owned(),
            status,
            values: if status == ResourceIndexFieldValueStatus::Known {
                vec![json!("Tamayura")]
            } else {
                Vec::new()
            },
            evidence_urls: Vec::new(),
        }
    }

    fn classification(status: ResourceIndexFieldValueStatus) -> ResourceIndexClassificationFact {
        ResourceIndexClassificationFact {
            item_id: "item-1".to_owned(),
            generated: ResourceIndexClassificationValue {
                status,
                classification_id: (status == ResourceIndexFieldValueStatus::Known)
                    .then(|| "video.animation".to_owned()),
                confidence_basis_points: Some(9_000),
                rationale: Some("Bounded classification".to_owned()),
                provenance: provenance(ResourceIndexFactProvenanceKind::ModelGenerated),
            },
            human_override: None,
        }
    }

    fn snapshot(
        title_status: ResourceIndexFieldValueStatus,
        classification_status: ResourceIndexFieldValueStatus,
    ) -> ResourceIndexFactSnapshot {
        ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 1,
            generation: 1,
            credential_revision: 3,
            source_fingerprint_sha256: "a".repeat(64),
            item_ids: vec!["item-1".to_owned()],
            required_facts: vec![ResourceIndexFactKey {
                item_id: Some("item-1".to_owned()),
                field_id: "identity.title".to_owned(),
            }],
            script_values: Vec::new(),
            generated_values: vec![ResourceIndexGeneratedFactValue {
                item_id: Some("item-1".to_owned()),
                value: value("identity.title", title_status),
                provenance: provenance(ResourceIndexFactProvenanceKind::ModelGenerated),
            }],
            human_overrides: Vec::new(),
            classifications: vec![classification(classification_status)],
            requires_review: false,
            captured_at_unix_ms: 1,
        }
    }

    fn two_item_snapshot() -> ResourceIndexFactSnapshot {
        let mut snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        snapshot.item_ids.push("item-2".to_owned());
        snapshot.required_facts.push(ResourceIndexFactKey {
            item_id: Some("item-2".to_owned()),
            field_id: "identity.title".to_owned(),
        });
        snapshot
            .generated_values
            .push(ResourceIndexGeneratedFactValue {
                item_id: Some("item-2".to_owned()),
                value: value("identity.title", ResourceIndexFieldValueStatus::Known),
                provenance: provenance(ResourceIndexFactProvenanceKind::ModelGenerated),
            });
        let mut second = classification(ResourceIndexFieldValueStatus::Known);
        second.item_id = "item-2".to_owned();
        snapshot.classifications.push(second);
        snapshot
    }

    fn review_unit(
        snapshot: &ResourceIndexFactSnapshot,
        unit_id: &str,
        item_ids: &[&str],
        containing_group: Option<&str>,
    ) -> ResourceIndexFactReviewUnit {
        let item_ids = item_ids
            .iter()
            .map(|item_id| (*item_id).to_owned())
            .collect::<Vec<_>>();
        ResourceIndexFactReviewUnit {
            unit_id: unit_id.to_owned(),
            unit_fact_sha256: snapshot
                .canonical_item_subset_sha256(&item_ids)
                .expect("unit digest"),
            item_ids,
            containing_group: containing_group.map(str::to_owned),
            internal_group_key: format!("group-key-{unit_id}"),
            source_fingerprint_sha256: "a".repeat(64),
            fact_generation: 1,
            origin_run_id: "run-1".to_owned(),
            completed_at_unix_ms: 2,
            status: ResourceIndexFactReviewUnitStatus::Pending,
            reviewed_at_unix_ms: None,
        }
    }

    #[test]
    fn historical_snapshots_default_out_of_review_without_changing_their_digest_shape() {
        let legacy = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        let encoded = serde_json::to_value(&legacy).expect("legacy snapshot JSON");
        assert!(encoded.get("requires_review").is_none());
        let decoded =
            serde_json::from_value::<ResourceIndexFactSnapshot>(encoded).expect("legacy snapshot");
        assert!(!decoded.requires_review);
        assert_eq!(
            decoded.canonical_sha256().expect("decoded digest"),
            legacy.canonical_sha256().expect("legacy digest")
        );
    }

    #[test]
    fn historical_stage_state_without_review_units_remains_readable() {
        let mut encoded =
            serde_json::to_value(ResourceIndexStageState::default()).expect("stage state JSON");
        encoded
            .as_object_mut()
            .expect("stage state object")
            .remove("review_units");

        let decoded =
            serde_json::from_value::<ResourceIndexStageState>(encoded).expect("historical state");
        assert!(decoded.review_units.is_empty());
        decoded
            .validate()
            .expect("empty legacy compatibility state");
    }

    #[test]
    fn review_units_require_exact_non_overlapping_snapshot_coverage() {
        let snapshot = two_item_snapshot();
        let complete_unit = review_unit(
            &snapshot,
            "fact-review-unit-1",
            &["item-1", "item-2"],
            Some("artbooks"),
        );
        let mut state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(snapshot),
            boundary_review: Vec::new(),
            review_units: vec![complete_unit],
            receipts: ResourceIndexStageReceipts::default(),
        };
        state.validate().expect("one complete containment unit");

        let mut stale_digest = state.clone();
        stale_digest
            .fact_snapshot
            .as_mut()
            .expect("snapshot")
            .generated_values[0]
            .value
            .values = vec![json!("Changed after unit completion")];
        assert!(
            stale_digest.validate().is_err(),
            "unit digest must bind the exact persisted fact subset"
        );

        state.review_units[0].item_ids.pop();
        assert!(
            state.validate().is_err(),
            "a partially persisted containment unit cannot become a checkpoint"
        );

        state.review_units = vec![
            review_unit(
                state.fact_snapshot.as_ref().expect("snapshot"),
                "fact-review-unit-1",
                &["item-1"],
                Some("artbooks"),
            ),
            review_unit(
                state.fact_snapshot.as_ref().expect("snapshot"),
                "fact-review-unit-2",
                &["item-1", "item-2"],
                Some("artbooks"),
            ),
        ];
        assert!(
            state.validate().is_err(),
            "an item cannot be committed into two review units"
        );
    }

    #[test]
    fn review_unit_digest_and_review_time_are_strict() {
        let snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        let mut unit = review_unit(&snapshot, "fact-review-unit-1", &["item-1"], None);
        unit.validate().expect("pending completed unit");

        unit.unit_fact_sha256 = "not-a-digest".to_owned();
        assert!(unit.validate().is_err());
        unit.unit_fact_sha256 = "b".repeat(64);

        unit.status = ResourceIndexFactReviewUnitStatus::Reviewed;
        assert!(
            unit.validate().is_err(),
            "reviewed status requires its persisted acknowledgement time"
        );
        unit.reviewed_at_unix_ms = Some(unit.completed_at_unix_ms - 1);
        assert!(
            unit.validate().is_err(),
            "review cannot predate atomic unit completion"
        );
        unit.reviewed_at_unix_ms = Some(unit.completed_at_unix_ms);
        unit.validate().expect("reviewed unit timestamp");
    }

    #[test]
    fn review_completion_uses_effective_model_values_and_ignores_unknown_script_facts() {
        let mut reviewable = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        reviewable.requires_review = true;
        reviewable.script_values.push(ResourceIndexScriptFactValue {
            item_id: Some("item-1".to_owned()),
            value: value(
                "technical.optional_probe",
                ResourceIndexFieldValueStatus::Unknown,
            ),
            provenance: provenance(ResourceIndexFactProvenanceKind::Script),
        });
        assert!(reviewable.is_review_complete());
        assert!(reviewable.is_item_review_complete("item-1"));
        assert!(!reviewable.is_item_review_complete("missing-item"));

        reviewable.generated_values[0].value =
            value("identity.title", ResourceIndexFieldValueStatus::Unknown);
        assert!(!reviewable.is_review_complete());
        assert!(!reviewable.is_item_review_complete("item-1"));
        reviewable
            .human_overrides
            .push(ResourceIndexHumanFactOverride {
                item_id: Some("item-1".to_owned()),
                value: value("identity.title", ResourceIndexFieldValueStatus::Known),
                provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
            });
        assert!(reviewable.is_review_complete());
        assert!(reviewable.is_item_review_complete("item-1"));

        reviewable.classifications[0].generated = ResourceIndexClassificationValue {
            status: ResourceIndexFieldValueStatus::Unknown,
            classification_id: None,
            confidence_basis_points: None,
            rationale: Some("Needs a human classification.".to_owned()),
            provenance: provenance(ResourceIndexFactProvenanceKind::ModelGenerated),
        };
        assert!(!reviewable.is_review_complete());
        assert!(!reviewable.is_item_review_complete("item-1"));
    }

    fn facts_receipt(
        snapshot: &ResourceIndexFactSnapshot,
        status: ResourceIndexStageReceiptStatus,
    ) -> ResourceIndexFactsReceipt {
        ResourceIndexFactsReceipt {
            receipt_id: "facts-1".to_owned(),
            run_id: "run-1".to_owned(),
            status,
            fact_snapshot_revision: snapshot.revision,
            fact_snapshot_sha256: snapshot.canonical_sha256().expect("snapshot digest"),
            completed_at_unix_ms: 2,
        }
    }

    fn classification_receipt(
        snapshot: &ResourceIndexFactSnapshot,
        receipt_id: &str,
        status: ResourceIndexStageReceiptStatus,
        item_ids: &[&str],
    ) -> ResourceIndexClassificationReceipt {
        ResourceIndexClassificationReceipt {
            receipt_id: receipt_id.to_owned(),
            run_id: "run-1".to_owned(),
            status,
            fact_snapshot_revision: snapshot.revision,
            fact_snapshot_sha256: snapshot.canonical_sha256().expect("snapshot digest"),
            pipeline_id: "resource.pipeline".to_owned(),
            pipeline_version: 1,
            item_ids: item_ids
                .iter()
                .map(|item_id| (*item_id).to_owned())
                .collect(),
            completed_at_unix_ms: 3,
        }
    }

    fn knowledge_receipt(
        snapshot: &ResourceIndexFactSnapshot,
        classification_receipt_ids: &[&str],
    ) -> ResourceIndexKnowledgeReceipt {
        ResourceIndexKnowledgeReceipt {
            receipt_id: "knowledge-1".to_owned(),
            run_id: "run-1".to_owned(),
            status: ResourceIndexStageReceiptStatus::Completed,
            fact_snapshot_revision: snapshot.revision,
            fact_snapshot_sha256: snapshot.canonical_sha256().expect("snapshot digest"),
            classification_receipt_ids: classification_receipt_ids
                .iter()
                .map(|receipt_id| (*receipt_id).to_owned())
                .collect(),
            pipeline_id: "resource.knowledge".to_owned(),
            pipeline_version: 1,
            completed_at_unix_ms: 4,
        }
    }

    fn knowledge_input(snapshot: &ResourceIndexFactSnapshot) -> ResourceIndexKnowledgeStageInput {
        let classification_receipts = if snapshot.item_ids.len() == 1 {
            vec![classification_receipt(
                snapshot,
                "classification-1",
                ResourceIndexStageReceiptStatus::Completed,
                &["item-1"],
            )]
        } else {
            vec![
                classification_receipt(
                    snapshot,
                    "classification-1",
                    ResourceIndexStageReceiptStatus::Completed,
                    &["item-1"],
                ),
                classification_receipt(
                    snapshot,
                    "classification-2",
                    ResourceIndexStageReceiptStatus::Completed,
                    &["item-2"],
                ),
            ]
        };
        ResourceIndexKnowledgeStageInput {
            resource_id: 7,
            fact_snapshot_revision: snapshot.revision,
            fact_snapshot_sha256: snapshot.canonical_sha256().expect("snapshot digest"),
            fact_snapshot_item_ids: snapshot.item_ids.clone(),
            classification_receipt_ids: classification_receipts
                .iter()
                .map(|receipt| receipt.receipt_id.clone())
                .collect(),
            classification_receipts,
            artifact_refs: Vec::new(),
        }
    }

    fn knowledge_artifact(item_id: Option<&str>) -> ResourceIndexArtifactRef {
        ResourceIndexArtifactRef {
            artifact_id: "artifact-1".to_owned(),
            item_id: item_id.map(str::to_owned),
            field_id: "knowledge.review".to_owned(),
            kind: ResourceIndexArtifactKind::RelatedArticle,
            origin: ResourceIndexArtifactOrigin::ExternalSource,
            title: "Published review".to_owned(),
            lead: "Review lead".to_owned(),
            summary: "Review summary".to_owned(),
            source_urls: vec!["https://example.com/review".to_owned()],
            sha256: None,
            body_bytes: None,
            extension_namespace: None,
            extension_ref: None,
            availability: ResourceIndexArtifactAvailability::SourceOnly,
        }
    }

    #[test]
    fn sha256_implementation_matches_the_standard_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn facts_receipt_is_bound_to_the_actual_canonical_snapshot() {
        let snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        let mut state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(facts_receipt(
                    &snapshot,
                    ResourceIndexStageReceiptStatus::Completed,
                )),
                ..Default::default()
            },
            fact_snapshot: Some(snapshot),
        };
        state
            .validate()
            .expect("receipt matches canonical snapshot");

        state
            .fact_snapshot
            .as_mut()
            .expect("snapshot")
            .captured_at_unix_ms += 1;
        assert!(
            state.validate().is_err(),
            "a syntactically valid stale digest must not validate"
        );
    }

    #[test]
    fn execution_modes_enforce_their_stage_boundaries() {
        let snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        let facts = facts_receipt(&snapshot, ResourceIndexStageReceiptStatus::Completed);
        let classification = classification_receipt(
            &snapshot,
            "classification-1",
            ResourceIndexStageReceiptStatus::Completed,
            &["item-1"],
        );

        let facts_only = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::FactsOnly,
            fact_snapshot: Some(snapshot.clone()),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(facts.clone()),
                classifications: vec![classification.clone()],
                knowledge: Vec::new(),
            },
        };
        assert!(facts_only.validate().is_err());
        assert!(!facts_only.can_enter_classification_stage());

        let classification_only = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::ClassificationPipeline,
            fact_snapshot: Some(snapshot.clone()),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(facts.clone()),
                classifications: Vec::new(),
                knowledge: Vec::new(),
            },
        };
        classification_only
            .validate()
            .expect("classification mode may wait after completed resolved facts");
        assert!(classification_only.can_enter_classification_stage());

        let mut blocked = classification_only;
        blocked.receipts.facts.as_mut().expect("facts").status =
            ResourceIndexStageReceiptStatus::Blocked;
        assert!(blocked.validate().is_err());

        let with_knowledge = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::ClassificationPipeline,
            fact_snapshot: Some(snapshot.clone()),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(facts),
                classifications: vec![classification],
                knowledge: vec![knowledge_receipt(&snapshot, &["classification-1"])],
            },
        };
        assert!(with_knowledge.validate().is_err());
    }

    #[test]
    fn completed_classification_stage_covers_snapshot_exactly_once() {
        let snapshot = two_item_snapshot();
        let facts = facts_receipt(&snapshot, ResourceIndexStageReceiptStatus::Completed);
        let first = classification_receipt(
            &snapshot,
            "classification-1",
            ResourceIndexStageReceiptStatus::Completed,
            &["item-1"],
        );
        let second = classification_receipt(
            &snapshot,
            "classification-2",
            ResourceIndexStageReceiptStatus::Completed,
            &["item-2"],
        );
        let mut state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(snapshot.clone()),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(facts),
                classifications: vec![first, second],
                knowledge: vec![knowledge_receipt(
                    &snapshot,
                    &["classification-1", "classification-2"],
                )],
            },
        };
        state
            .validate()
            .expect("complete disjoint coverage feeds knowledge");

        state.receipts.knowledge.clear();
        state.receipts.classifications[1].item_ids = vec!["item-1".to_owned()];
        assert!(
            state.validate().is_err(),
            "receipt item sets cannot overlap"
        );

        state.receipts.classifications[1].item_ids = vec!["item-3".to_owned()];
        assert!(
            state.validate().is_err(),
            "receipt items must belong to the snapshot"
        );

        state.receipts.classifications.pop();
        assert!(
            state.validate().is_err(),
            "an all-completed Stage 2 cannot leave an item uncovered"
        );
    }

    #[test]
    fn knowledge_requires_a_fully_completed_classification_stage() {
        let snapshot = two_item_snapshot();
        let mut second = classification_receipt(
            &snapshot,
            "classification-2",
            ResourceIndexStageReceiptStatus::Failed,
            &["item-2"],
        );
        let mut state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(snapshot.clone()),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(facts_receipt(
                    &snapshot,
                    ResourceIndexStageReceiptStatus::Completed,
                )),
                classifications: vec![
                    classification_receipt(
                        &snapshot,
                        "classification-1",
                        ResourceIndexStageReceiptStatus::Completed,
                        &["item-1"],
                    ),
                    second.clone(),
                ],
                knowledge: Vec::new(),
            },
        };
        state
            .validate()
            .expect("partial Stage 2 failure remains a truthful resumable state");
        state.receipts.knowledge = vec![knowledge_receipt(&snapshot, &["classification-1"])];
        assert!(
            state.validate().is_err(),
            "knowledge cannot consume a partially failed Stage 2"
        );

        second.status = ResourceIndexStageReceiptStatus::Completed;
        state.receipts.classifications[1] = second;
        state.receipts.knowledge[0].classification_receipt_ids =
            vec!["classification-2".to_owned()];
        state
            .validate()
            .expect("knowledge may reference any completed receipt after full Stage 2 completion");
    }

    #[test]
    fn every_valid_status_finishes_automatic_work_but_only_concrete_values_pass_review() {
        assert!(ResourceIndexFieldValueStatus::Known.is_terminal());
        assert!(ResourceIndexFieldValueStatus::NotAvailable.is_terminal());
        assert!(ResourceIndexFieldValueStatus::Unknown.is_terminal());
        assert!(ResourceIndexFieldValueStatus::Conflict.is_terminal());
        assert!(ResourceIndexFieldValueStatus::NeedsConfirmation.is_terminal());
        assert!(ResourceIndexFieldValueStatus::Known.passes_review());
        assert!(ResourceIndexFieldValueStatus::NotAvailable.passes_review());
        assert!(!ResourceIndexFieldValueStatus::Unknown.passes_review());
        assert!(!ResourceIndexFieldValueStatus::Conflict.passes_review());
        assert!(!ResourceIndexFieldValueStatus::NeedsConfirmation.passes_review());
    }

    #[test]
    fn unknown_is_data_state_and_never_a_placeholder_value() {
        let unknown = value("identity.title", ResourceIndexFieldValueStatus::Unknown);
        assert!(unknown.validate().is_ok());
        assert!(unknown.values.is_empty());

        let placeholder = ResourceIndexFieldValue {
            values: vec![json!("暂无")],
            ..value("identity.title", ResourceIndexFieldValueStatus::Known)
        };
        assert!(placeholder.validate().is_err());
    }

    #[test]
    fn classification_unknown_is_terminal_but_blocks_stage_two() {
        let snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Unknown,
        );
        snapshot.validate().expect("valid explicit unknown");
        assert!(snapshot.is_terminal());
        assert!(!snapshot.can_enter_classification_stage());
    }

    #[test]
    fn needs_confirmation_finishes_automatic_work_but_blocks_stage_two_review_gate() {
        let snapshot = snapshot(
            ResourceIndexFieldValueStatus::NeedsConfirmation,
            ResourceIndexFieldValueStatus::Known,
        );
        snapshot.validate().expect("valid pending fact");
        assert!(snapshot.is_terminal());
        assert!(!snapshot.can_enter_classification_stage());
        let digest = snapshot.canonical_sha256().expect("snapshot digest");

        let state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: Some(snapshot),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(ResourceIndexFactsReceipt {
                    receipt_id: "facts-1".to_owned(),
                    run_id: "run-1".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 1,
                    fact_snapshot_sha256: digest,
                    completed_at_unix_ms: 2,
                }),
                ..Default::default()
            },
        };
        state.validate().expect("frozen review receipt is truthful");
        assert!(!state.can_enter_classification_stage());
    }

    #[test]
    fn human_override_can_only_layer_generated_facts() {
        let mut generated = snapshot(
            ResourceIndexFieldValueStatus::Unknown,
            ResourceIndexFieldValueStatus::Known,
        );
        generated
            .human_overrides
            .push(ResourceIndexHumanFactOverride {
                item_id: Some("item-1".to_owned()),
                value: value("identity.title", ResourceIndexFieldValueStatus::Known),
                provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
            });
        generated.validate().expect("generated fact override");
        assert!(generated.is_terminal());
        assert_eq!(
            generated.generated_values[0].value.status,
            ResourceIndexFieldValueStatus::Unknown
        );

        let mut script = generated;
        script.human_overrides.clear();
        script.script_values.push(ResourceIndexScriptFactValue {
            item_id: Some("item-1".to_owned()),
            value: value(
                "script.detected_title",
                ResourceIndexFieldValueStatus::Known,
            ),
            provenance: provenance(ResourceIndexFactProvenanceKind::Script),
        });
        script.human_overrides.push(ResourceIndexHumanFactOverride {
            item_id: Some("item-1".to_owned()),
            value: value(
                "script.detected_title",
                ResourceIndexFieldValueStatus::Known,
            ),
            provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
        });
        assert!(
            script.validate().is_err(),
            "script facts cannot be override targets"
        );
    }

    #[test]
    fn fact_evidence_is_bound_to_the_provenance_layer() {
        let source = "https://example.com/title".to_owned();
        let mut generated = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        generated.generated_values[0].value.evidence_urls = vec![source.clone()];
        generated.generated_values[0].provenance.source_urls = vec![source.clone()];
        generated
            .validate()
            .expect("model evidence matches its provenance exactly");

        generated.generated_values[0]
            .provenance
            .source_urls
            .push("https://example.com/unclaimed".to_owned());
        assert!(
            generated.validate().is_err(),
            "a model provenance superset cannot silently claim field evidence"
        );

        let mut script = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        script.required_facts.clear();
        script.generated_values.clear();
        script.script_values.push(ResourceIndexScriptFactValue {
            item_id: Some("item-1".to_owned()),
            value: ResourceIndexFieldValue {
                evidence_urls: vec![source.clone()],
                ..value(
                    "script.detected_title",
                    ResourceIndexFieldValueStatus::Known,
                )
            },
            provenance: provenance(ResourceIndexFactProvenanceKind::Script),
        });
        assert!(
            script.validate().is_err(),
            "script output cannot attach network evidence"
        );

        let mut imported = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        imported.generated_values[0].provenance =
            provenance(ResourceIndexFactProvenanceKind::LegacyImport);
        imported.generated_values[0].value.evidence_urls = vec![source.clone()];
        imported.generated_values[0].provenance.source_urls = vec![source];
        assert!(
            imported.validate().is_err(),
            "legacy import cannot be upgraded into network evidence by matching two fields"
        );
    }

    #[test]
    fn human_evidence_requires_an_exact_non_model_audit_source() {
        let source = "https://example.com/human-source".to_owned();
        let mut snapshot = snapshot(
            ResourceIndexFieldValueStatus::Unknown,
            ResourceIndexFieldValueStatus::Known,
        );
        let mut human_provenance = provenance(ResourceIndexFactProvenanceKind::HumanOverride);
        human_provenance.source_urls = vec![source.clone()];
        snapshot.human_overrides = vec![ResourceIndexHumanFactOverride {
            item_id: Some("item-1".to_owned()),
            value: ResourceIndexFieldValue {
                evidence_urls: vec![source],
                ..value("identity.title", ResourceIndexFieldValueStatus::Known)
            },
            provenance: human_provenance,
        }];
        snapshot
            .validate()
            .expect("a human may explicitly cite the exact source they used");

        snapshot.human_overrides[0].value.evidence_urls.clear();
        assert!(
            snapshot.validate().is_err(),
            "human provenance cannot carry hidden model-style evidence"
        );

        let mut patch_provenance = provenance(ResourceIndexFactProvenanceKind::HumanOverride);
        patch_provenance.source_urls = vec!["https://example.com/patch-source".to_owned()];
        let mismatched_patch = ResourceIndexFactOverridePatch {
            item_id: Some("item-1".to_owned()),
            field_id: "identity.title".to_owned(),
            replacement: Some(value(
                "identity.title",
                ResourceIndexFieldValueStatus::Known,
            )),
            provenance: patch_provenance,
        };
        assert!(
            mismatched_patch.validate().is_err(),
            "a human patch request is rejected before it can create mismatched evidence"
        );
    }

    #[test]
    fn knowledge_output_binds_completed_upstreams_and_snapshot_items() {
        let snapshot = two_item_snapshot();
        let input = knowledge_input(&snapshot);
        let output = ResourceIndexKnowledgeStageOutput {
            resource_id: input.resource_id,
            artifact_refs: vec![knowledge_artifact(Some("item-1"))],
            receipt: knowledge_receipt(&snapshot, &["classification-1", "classification-2"]),
        };
        output
            .validate_against(&input)
            .expect("knowledge output binds the complete Stage 2 publication");

        let mut wrong_resource = output.clone();
        wrong_resource.resource_id += 1;
        assert!(wrong_resource.validate_against(&input).is_err());

        let mut wrong_snapshot = output.clone();
        wrong_snapshot.receipt.fact_snapshot_revision += 1;
        assert!(wrong_snapshot.validate_against(&input).is_err());

        let mut partial_receipts = output.clone();
        partial_receipts.receipt.classification_receipt_ids = vec!["classification-1".to_owned()];
        assert!(partial_receipts.validate_against(&input).is_err());

        let mut foreign_item = output;
        foreign_item.artifact_refs[0].item_id = Some("item-foreign".to_owned());
        assert!(
            foreign_item.validate_against(&input).is_err(),
            "an artifact cannot escape the input fact snapshot item set"
        );
    }

    #[test]
    fn knowledge_input_rejects_non_completed_or_incomplete_upstreams() {
        let snapshot = two_item_snapshot();
        let mut input = knowledge_input(&snapshot);
        input.classification_receipts[1].status = ResourceIndexStageReceiptStatus::Failed;
        assert!(
            input.validate().is_err(),
            "Stage 3 cannot consume any non-completed Stage 2 receipt"
        );

        let mut missing_item = knowledge_input(&snapshot);
        missing_item.classification_receipts[1].item_ids.clear();
        assert!(
            missing_item.validate().is_err(),
            "completed upstream receipts must cover the input snapshot exactly"
        );

        let mut projected_ids_drift = knowledge_input(&snapshot);
        projected_ids_drift.classification_receipt_ids = vec!["classification-1".to_owned()];
        assert!(
            projected_ids_drift.validate().is_err(),
            "the compatibility ID projection cannot omit a published receipt"
        );
    }

    #[test]
    fn only_completed_knowledge_outputs_publish_artifacts() {
        let snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        for status in [
            ResourceIndexStageReceiptStatus::Blocked,
            ResourceIndexStageReceiptStatus::Failed,
            ResourceIndexStageReceiptStatus::Cancelled,
        ] {
            let mut receipt = knowledge_receipt(&snapshot, &["classification-1"]);
            receipt.status = status;
            let output = ResourceIndexKnowledgeStageOutput {
                resource_id: 7,
                artifact_refs: vec![knowledge_artifact(None)],
                receipt,
            };
            assert!(
                output.validate().is_err(),
                "{status:?} output must not publish artifacts"
            );
        }
    }

    #[test]
    fn legacy_knowledge_input_json_still_deserializes_but_cannot_execute_unproven() {
        let decoded: ResourceIndexKnowledgeStageInput = serde_json::from_value(json!({
            "resource_id": 7,
            "fact_snapshot_revision": 1,
            "fact_snapshot_sha256": "a".repeat(64),
            "classification_receipt_ids": ["classification-1"],
            "artifact_refs": []
        }))
        .expect("new proof fields remain serde-defaulted for stored JSON compatibility");
        assert!(decoded.classification_receipts.is_empty());
        assert!(decoded.fact_snapshot_item_ids.is_empty());
        assert!(
            decoded.validate().is_err(),
            "legacy input without completed receipt proofs cannot start Stage 3"
        );
    }

    #[test]
    fn legacy_stage_state_is_the_only_default_for_old_json() {
        let state: ResourceIndexStageState =
            serde_json::from_value(json!({})).expect("default old state");
        assert_eq!(
            state.execution_mode,
            ResourceIndexStageExecutionMode::LegacyMonolith
        );
        state.validate().expect("empty legacy state");
    }

    #[test]
    fn legacy_import_snapshot_is_terminal_but_never_reenters_stage_two() {
        let mut imported = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Unknown,
        );
        for fact in &mut imported.generated_values {
            fact.provenance = provenance(ResourceIndexFactProvenanceKind::LegacyImport);
        }
        for classification in &mut imported.classifications {
            classification.generated.provenance =
                provenance(ResourceIndexFactProvenanceKind::LegacyImport);
        }
        let digest = imported.canonical_sha256().expect("legacy snapshot digest");
        let state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::LegacyMonolith,
            fact_snapshot: Some(imported),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(ResourceIndexFactsReceipt {
                    receipt_id: "legacy-facts-1".to_owned(),
                    run_id: "legacy-run-1".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 1,
                    fact_snapshot_sha256: digest.clone(),
                    completed_at_unix_ms: 2,
                }),
                classifications: vec![ResourceIndexClassificationReceipt {
                    receipt_id: "legacy-classification-1".to_owned(),
                    run_id: "legacy-run-1".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 1,
                    fact_snapshot_sha256: digest,
                    pipeline_id: "temporary.direct_index".to_owned(),
                    pipeline_version: 2,
                    item_ids: vec!["item-1".to_owned()],
                    completed_at_unix_ms: 2,
                }],
                knowledge: Vec::new(),
            },
        };
        state.validate().expect("strict legacy import state");
        assert!(!state.can_enter_classification_stage());

        let mut regenerated = state;
        regenerated
            .fact_snapshot
            .as_mut()
            .expect("legacy snapshot")
            .generation = 2;
        assert!(regenerated.validate().is_err());
    }

    #[test]
    fn legacy_import_allows_a_real_empty_item_set_without_fabricating_a_root_item() {
        let imported = ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 1,
            generation: 1,
            credential_revision: 1,
            source_fingerprint_sha256: "d".repeat(64),
            item_ids: Vec::new(),
            required_facts: vec![ResourceIndexFactKey {
                item_id: None,
                field_id: "package.name".to_owned(),
            }],
            script_values: Vec::new(),
            generated_values: vec![ResourceIndexGeneratedFactValue {
                item_id: None,
                value: value("package.name", ResourceIndexFieldValueStatus::Known),
                provenance: provenance(ResourceIndexFactProvenanceKind::LegacyImport),
            }],
            human_overrides: Vec::new(),
            classifications: Vec::new(),
            requires_review: false,
            captured_at_unix_ms: 1,
        };
        let digest = imported.canonical_sha256().expect("legacy snapshot digest");
        let state = ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::LegacyMonolith,
            fact_snapshot: Some(imported),
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts {
                facts: Some(ResourceIndexFactsReceipt {
                    receipt_id: "legacy-empty-facts".to_owned(),
                    run_id: "legacy-empty-run".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 1,
                    fact_snapshot_sha256: digest.clone(),
                    completed_at_unix_ms: 2,
                }),
                classifications: vec![ResourceIndexClassificationReceipt {
                    receipt_id: "legacy-empty-classification".to_owned(),
                    run_id: "legacy-empty-run".to_owned(),
                    status: ResourceIndexStageReceiptStatus::Completed,
                    fact_snapshot_revision: 1,
                    fact_snapshot_sha256: digest,
                    pipeline_id: "temporary.direct_index".to_owned(),
                    pipeline_version: 2,
                    item_ids: Vec::new(),
                    completed_at_unix_ms: 2,
                }],
                knowledge: Vec::new(),
            },
        };
        state.validate().expect("empty v1 normalization");
        assert!(
            state
                .fact_snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.item_ids.is_empty())
        );
        assert!(!state.can_enter_classification_stage());
    }

    #[test]
    fn fact_patch_is_revision_bound_and_human_only() {
        let request = ResourceIndexFactPatchRequest {
            entry_id: "entry-1".to_owned(),
            precondition: RevisionedWritePrecondition {
                target_type: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
                target_id: "entry-1".to_owned(),
                expected_revision: 4,
            },
            expected_document_revision: 9,
            expected_generation: 2,
            field_overrides: vec![ResourceIndexFactOverridePatch {
                item_id: Some("item-1".to_owned()),
                field_id: "identity.title".to_owned(),
                replacement: Some(value(
                    "identity.title",
                    ResourceIndexFieldValueStatus::Known,
                )),
                provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
            }],
            classification_overrides: Vec::new(),
            item_instruction_updates: Vec::new(),
        };
        request.validate().expect("valid CAS patch");

        let mut patched_snapshot = snapshot(
            ResourceIndexFieldValueStatus::Known,
            ResourceIndexFieldValueStatus::Known,
        );
        patched_snapshot.revision = 5;
        patched_snapshot.generation = 2;
        let applied = ResourceIndexFactPatchResult {
            disposition: ResourceIndexFactPatchDisposition::Applied,
            document_revision: 10,
            snapshot: Some(patched_snapshot.clone()),
            conflict: None,
        };
        applied
            .validate_against(&request)
            .expect("human patch preserves generation and increments revisions");
        patched_snapshot.generation = 3;
        let invalid_generation = ResourceIndexFactPatchResult {
            snapshot: Some(patched_snapshot),
            ..applied
        };
        assert!(invalid_generation.validate_against(&request).is_err());

        let conflict = ResourceIndexFactPatchResult {
            disposition: ResourceIndexFactPatchDisposition::RevisionConflict,
            document_revision: 9,
            snapshot: None,
            conflict: Some(RevisionedWriteConflict {
                kind: RevisionedWriteConflictKind::RevisionChanged,
                precondition: request.precondition.clone(),
                current_revision: Some(5),
                resolutions: vec![
                    RevisionedWriteResolution::Refresh,
                    RevisionedWriteResolution::Cancel,
                ],
            }),
        };
        conflict
            .validate_against(&request)
            .expect("valid conflict result binds the originating request");

        let mut unrelated_conflict = conflict;
        unrelated_conflict
            .conflict
            .as_mut()
            .expect("conflict details")
            .precondition
            .target_id = "entry-2".to_owned();
        assert!(unrelated_conflict.validate_against(&request).is_err());

        let mut overflowing = request;
        overflowing.precondition.expected_revision = u64::MAX;
        assert!(overflowing.validate().is_err());
    }

    #[test]
    fn classification_override_replacement_must_copy_exact_human_provenance() {
        let patch_provenance = provenance(ResourceIndexFactProvenanceKind::HumanOverride);
        let patch = ResourceIndexClassificationOverridePatch {
            item_id: "item-1".to_owned(),
            replacement: Some(ResourceIndexClassificationValue {
                status: ResourceIndexFieldValueStatus::Known,
                classification_id: Some("video.animation".to_owned()),
                confidence_basis_points: Some(10_000),
                rationale: Some("Confirmed by the user".to_owned()),
                provenance: patch_provenance.clone(),
            }),
            provenance: patch_provenance,
        };
        patch.validate().expect("exact replacement provenance");

        let mut mismatched = patch;
        mismatched
            .replacement
            .as_mut()
            .expect("replacement")
            .provenance
            .recorded_at_unix_ms = 2;
        assert!(mismatched.validate().is_err());
    }

    #[test]
    fn human_override_replacements_cannot_create_pending_work() {
        let pending_field = ResourceIndexFactOverridePatch {
            item_id: Some("item-1".to_owned()),
            field_id: "identity.title".to_owned(),
            replacement: Some(value(
                "identity.title",
                ResourceIndexFieldValueStatus::NeedsConfirmation,
            )),
            provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
        };
        assert!(pending_field.validate().is_err());

        let patch_provenance = provenance(ResourceIndexFactProvenanceKind::HumanOverride);
        let pending_classification = ResourceIndexClassificationOverridePatch {
            item_id: "item-1".to_owned(),
            replacement: Some(ResourceIndexClassificationValue {
                status: ResourceIndexFieldValueStatus::NeedsConfirmation,
                classification_id: None,
                confidence_basis_points: None,
                rationale: Some("Still pending".to_owned()),
                provenance: patch_provenance.clone(),
            }),
            provenance: patch_provenance,
        };
        assert!(pending_classification.validate().is_err());

        let remove_override = ResourceIndexClassificationOverridePatch {
            item_id: "item-1".to_owned(),
            replacement: None,
            provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
        };
        remove_override
            .validate()
            .expect("removal may reveal a pending generated value");

        let mut invalid_snapshot = snapshot(
            ResourceIndexFieldValueStatus::NeedsConfirmation,
            ResourceIndexFieldValueStatus::NeedsConfirmation,
        );
        invalid_snapshot
            .human_overrides
            .push(ResourceIndexHumanFactOverride {
                item_id: Some("item-1".to_owned()),
                value: value(
                    "identity.title",
                    ResourceIndexFieldValueStatus::NeedsConfirmation,
                ),
                provenance: provenance(ResourceIndexFactProvenanceKind::HumanOverride),
            });
        invalid_snapshot.classifications[0].human_override = pending_classification.replacement;
        assert!(invalid_snapshot.validate().is_err());
    }
}
