use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    ContractValidationError, LLM_WEB_SEARCH_MAX_QUERY_CHARS, LLM_WEB_SEARCH_MAX_RESULTS,
    LLM_WEB_SEARCH_MAX_SNIPPET_CHARS, LLM_WEB_SEARCH_MAX_TITLE_CHARS, LLM_WEB_SEARCH_MAX_URL_CHARS,
    LlmWebSearchProvider, RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES,
    RESOURCE_INDEX_FACT_MAX_FIELD_DEFINITIONS, RESOURCE_INDEX_FACT_MAX_ITEMS,
    RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS, RESOURCE_INDEX_MAX_CLASSIFICATION_DEFINITIONS,
    RESOURCE_INDEX_PIPELINE_MAX_FIELD_VALUES, ResourceIndexBoundaryExpandPatch,
    ResourceIndexBoundaryResolutionPatch, ResourceIndexBoundaryReviewEntry,
    ResourceIndexClassificationOverridePatch, ResourceIndexContainingGroupMergePatch,
    ResourceIndexFactOverridePatch, ResourceIndexFactReviewUnit, ResourceIndexFactReviewUnitStatus,
    ResourceIndexFactSnapshot, ResourceIndexItemInstructionPatch,
    ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineUnknownPolicy, ResourceManagerResourceItem, ResourceReviewInvalidEntry,
    ResourceStage1ReviewProjection, ResourceStage1ReviewUnitSaveDecision,
    ResourceStage1StructureReviewProjection,
};

pub const RESOURCE_INDEX_REVIEW_MAX_BOUNDARY_OPERATIONS: usize =
    RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES + RESOURCE_INDEX_FACT_MAX_ITEMS;
pub const RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS: usize = 64;
pub const RESOURCE_INDEX_REVIEW_MAX_TOTAL_SEARCHES: u32 = 2_048;
pub const RESOURCE_INDEX_REVIEW_MAX_SEARCH_RESULT_SUMMARIES_PER_SEARCH: usize = 2;
pub const RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS_BYTES: usize = 131_072;
const RESOURCE_INDEX_REVIEW_MAX_SEARCH_ATTEMPTS: u8 = 3;

/// Whether one Stage 1 search was the broad first pass or a field-specific
/// follow-up. Diagnostics retain only bounded provider summaries, never page
/// contents, complete provider output, or model output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewSearchKind {
    Broad,
    Targeted,
}

/// Stable provenance for how the query text was chosen. `legacy_unknown`
/// allows an older completed run to remain reviewable without inventing
/// provenance that was never recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewSearchQueryOrigin {
    ModelPlanned,
    DeterministicFallback,
    TargetedFollowup,
    LegacyUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewSearchOutcome {
    EvidenceFound,
    NoResults,
    AllResultsRejected,
    SearchFailed,
}

/// Older executions did not evaluate result relevance separately. They are
/// marked explicitly instead of being presented as if a relevance decision
/// had occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewSearchRelevanceMode {
    Evaluated,
    LegacyUnchecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewSearchResultDisposition {
    EvidenceAccepted,
    Rejected,
}

/// A deliberately small search-result summary for human diagnosis. `snippet`
/// is only the bounded short summary returned by the search provider. Page
/// contents, prompts, raw provider responses, and credentials are never part
/// of this review contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewSearchResultSummary {
    pub rank: u32,
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
    pub disposition: ResourceIndexReviewSearchResultDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewSearchDiagnostic {
    /// One-based position in the complete search sequence for this review unit.
    pub sequence: u32,
    /// `None` identifies package-scoped facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_item_id: Option<String>,
    pub kind: ResourceIndexReviewSearchKind,
    pub query_origin: ResourceIndexReviewSearchQueryOrigin,
    pub covered_field_ids: Vec<String>,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<LlmWebSearchProvider>,
    pub outcome: ResourceIndexReviewSearchOutcome,
    pub relevance_mode: ResourceIndexReviewSearchRelevanceMode,
    pub attempt_count: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
    pub provider_truncated: bool,
    pub raw_result_count: u32,
    pub evidence_accepted_result_count: u32,
    pub rejected_result_count: u32,
    pub omitted_result_summary_count: u32,
    pub result_summaries: Vec<ResourceIndexReviewSearchResultSummary>,
}

/// Immutable, bounded diagnostic projection copied from one completed Stage 1
/// execution into its Pending review payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewSearchDiagnostics {
    pub origin_run_id: String,
    pub source_fingerprint_sha256: String,
    pub total_search_count: u32,
    pub omitted_search_count: u32,
    pub searches: Vec<ResourceIndexReviewSearchDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewLoadRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewLoadResult {
    pub review_required: bool,
    pub units: Vec<ResourceIndexReviewUnitView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage1_direct_reviews: Vec<ResourceStage1ReviewProjection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage1_direct_structure_reviews: Vec<ResourceStage1StructureReviewProjection>,
    /// Rows which remain durably active but cannot be decoded under the
    /// current Stage 1 review contract. They stay visible until the user
    /// explicitly quarantines them; one bad row never hides healthy work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_entries: Vec<ResourceReviewInvalidEntry>,
}

/// Immutable Stage 1 field scope projected from the batch that produced a
/// pending review unit. It is deliberately independent from the mutable index
/// settings shown elsewhere in Resource Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewFactFieldScope {
    Package,
    Item,
    PackageAndItem,
}

/// The minimum immutable field contract needed to render and validate a human
/// review without consulting today's mutable index settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewFactFieldContractView {
    pub field_id: String,
    pub display_name: String,
    pub explanation: String,
    pub filling_requirement: String,
    pub value_type: ResourceIndexPipelineFieldValueType,
    pub cardinality: ResourceIndexPipelineFieldCardinality,
    pub minimum_values: u16,
    pub maximum_values: u16,
    pub scope: ResourceIndexReviewFactFieldScope,
    pub unknown_policy: ResourceIndexPipelineUnknownPolicy,
    /// Frozen human-review rule. `not_available` is a terminal answer only
    /// when this flag is true; otherwise the reviewer must provide a value.
    #[serde(default)]
    pub not_available_allowed: bool,
    pub options: Vec<String>,
}

/// One classification option and its frozen executable pipeline identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewClassificationOptionView {
    pub classification_id: String,
    pub display_name: String,
    pub explanation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub pipeline_version: Option<u64>,
}

/// Frozen display and validation truth for one pending Fact unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewFactSchemaView {
    pub field_contracts: Vec<ResourceIndexReviewFactFieldContractView>,
    pub classification_options: Vec<ResourceIndexReviewClassificationOptionView>,
}

/// Public review-table projection. The discriminant is part of the serialized
/// view, while storage-only execution envelopes and boundary projections never
/// cross the IPC boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ResourceIndexReviewUnitView {
    Fact {
        entry_id: String,
        unit_id: String,
        payload_sha256: String,
        /// Digest of the automatic Pending payload with `review_draft` omitted.
        /// It changes after an AI refill but never changes merely because the
        /// user edits or clears a draft value.
        automatic_payload_sha256: String,
        package_name: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        completed_at_unix_ms: u64,
        review_unit: ResourceIndexFactReviewUnit,
        items: Vec<ResourceManagerResourceItem>,
        fact_snapshot: ResourceIndexFactSnapshot,
        /// Read-only bounded search evidence retained for audit. Historical
        /// queue entries omit it and remain valid.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search_diagnostics: Option<ResourceIndexReviewSearchDiagnostics>,
        /// The queue converter used internally by save paths may temporarily
        /// omit this projection. Every public load result must include it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frozen_schema: Option<ResourceIndexReviewFactSchemaView>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_draft: Option<ResourceIndexReviewFactDraft>,
    },
    Boundary {
        entry_id: String,
        unit_id: String,
        payload_sha256: String,
        /// Digest of the automatic Pending payload with `review_draft` omitted.
        automatic_payload_sha256: String,
        package_name: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        completed_at_unix_ms: u64,
        review_entries: Vec<ResourceIndexBoundaryReviewEntry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review_draft: Option<ResourceIndexReviewBoundaryDraft>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewSaveRequest {
    pub units: Vec<ResourceIndexReviewUnitSaveDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage1_direct_decisions: Vec<ResourceStage1ReviewUnitSaveDecision>,
}

/// The queue identity and immutable payload digest form the optimistic
/// publication fence. A stale browser cannot silently review a replacement
/// payload with the same display name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewUnitSaveDecision {
    pub entry_id: String,
    pub unit_id: String,
    pub payload_sha256: String,
    pub decision: ResourceIndexReviewDecision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum ResourceIndexReviewDecision {
    Fact(ResourceIndexReviewFactDecision),
    Boundary(ResourceIndexReviewBoundaryDecision),
}

/// With no structural action, all three vectors may be empty. That shape is the
/// explicit human confirmation of an already complete (all-black) result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewFactDecision {
    /// Queue-only review actions never publish the current Fact payload.
    /// Expansion/collapse re-verifies the frozen source fence before replacing
    /// the whole unit; discard removes the exact pending unit without a YCR
    /// write.
    #[serde(default)]
    pub structure_action: Option<ResourceIndexReviewFactStructureAction>,
    pub field_overrides: Vec<ResourceIndexFactOverridePatch>,
    pub classification_overrides: Vec<ResourceIndexClassificationOverridePatch>,
    pub item_instruction_updates: Vec<ResourceIndexItemInstructionPatch>,
    /// Optional durable row acknowledgements used only by the draft-save path.
    /// Publication ignores this metadata and still verifies the effective facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_acknowledgements: Option<ResourceIndexReviewFactAcknowledgements>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewFactAcknowledgements {
    /// Standalone item rows already explicitly accepted by the user. Complete
    /// containing groups remain indivisible and therefore never appear here.
    pub confirmed_standalone_item_ids: Vec<String>,
    /// The package-scoped row is independent from the first item that carries
    /// its execution ownership.
    pub package_facts_confirmed: bool,
}

/// Durable, still-unpublished edits for one Pending Fact unit.
///
/// Explicitly rejected automatic facts use separate tombstone vectors. This
/// preserves the established final-patch meaning of `replacement: None`
/// ("remove the human override and reveal generated") while allowing the review
/// table to render a rejected generated value as blank and still red.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewFactDraft {
    pub entry_id: String,
    pub unit_id: String,
    pub base_automatic_payload_sha256: String,
    pub item_ids: Vec<String>,
    pub decision: ResourceIndexReviewFactDecision,
    pub cleared_field_keys: Vec<crate::ResourceIndexFactKey>,
    pub cleared_classification_item_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_acknowledgements: Option<ResourceIndexReviewFactAcknowledgements>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

/// Durable partial choices for a still-incomplete Boundary review unit.
/// Choices are bound to the immutable automatic payload and are applied only
/// after every review entry has one explicit decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewBoundaryDraft {
    pub entry_id: String,
    pub unit_id: String,
    pub base_automatic_payload_sha256: String,
    pub decision: ResourceIndexReviewBoundaryDecision,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceIndexReviewFactStructureAction {
    /// Discards this complete pending Fact review unit at save time. The
    /// automatic payload and any persisted draft remain untouched until the
    /// queue row is atomically removed; no reviewed fact is published.
    DiscardPendingUnit,
    /// Expands every selected directory exactly one level. Multiple selections
    /// are carried together because replacing only part of one containing-group
    /// review unit would violate its atomic review boundary.
    ExpandItemsOneLevel { item_ids: Vec<String> },
    /// Replaces the complete containing-group unit with its parent directory as
    /// one blank resource item.
    CollapseContainingGroup,
}

/// Complete structural choice for a pending boundary unit. Unlike the legacy
/// document patch request, this is bound to the queue payload by its outer
/// decision and therefore carries no fabricated YCR revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewBoundaryDecision {
    pub resolve_boundaries: Vec<ResourceIndexBoundaryResolutionPatch>,
    pub expand_directories: Vec<ResourceIndexBoundaryExpandPatch>,
    pub reject_item_ids: Vec<String>,
    pub merge_containing_groups: Vec<ResourceIndexContainingGroupMergePatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewUnitSaveStatus {
    Published,
    /// The complete pending Fact review unit was atomically removed without
    /// publishing a YCR document or changing the resource catalog.
    Discarded,
    /// A pending Boundary row was atomically replaced by the complete set of
    /// human-determined pending Fact units. No YCR was published.
    Transitioned,
    RemainsPending,
    Conflict,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewUnitSaveOutcome {
    pub entry_id: String,
    pub unit_id: String,
    pub payload_sha256: String,
    pub status: ResourceIndexReviewUnitSaveStatus,
    /// Stable machine-readable code. Successful publication, discard, or
    /// boundary transition must not carry one.
    pub code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewSaveResult {
    pub outcomes: Vec<ResourceIndexReviewUnitSaveOutcome>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stage1_direct_outcomes: Vec<ResourceIndexReviewUnitSaveOutcome>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub remaining_unit_count: u64,
    pub review_complete: bool,
}

impl ResourceIndexReviewLoadResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let direct_unit_count = self
            .stage1_direct_reviews
            .iter()
            .try_fold(0usize, |count, review| {
                count.checked_add(review.units.len())
            })
            .ok_or_else(|| {
                invalid(
                    "resource_index_review_load_result",
                    "contains too many direct review units",
                )
            })?;
        if self.review_required
            == (self.units.is_empty()
                && direct_unit_count == 0
                && self.stage1_direct_structure_reviews.is_empty()
                && self.invalid_entries.is_empty())
            || self
                .units
                .len()
                .checked_add(direct_unit_count)
                .and_then(|count| count.checked_add(self.stage1_direct_structure_reviews.len()))
                .is_none_or(|count| count > RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS)
            || !self
                .units
                .windows(2)
                .all(|pair| pair[0].sort_key() < pair[1].sort_key())
            || !self.stage1_direct_reviews.windows(2).all(|pair| {
                (pair[0].session_id.as_str(), pair[0].generation)
                    < (pair[1].session_id.as_str(), pair[1].generation)
            })
            || !self.stage1_direct_structure_reviews.windows(2).all(|pair| {
                (pair[0].session_id.as_str(), pair[0].generation)
                    < (pair[1].session_id.as_str(), pair[1].generation)
            })
        {
            return Err(invalid(
                "resource_index_review_load_result",
                "must expose one bounded ordered queue snapshot",
            ));
        }
        for unit in &self.units {
            unit.validate()?;
            if matches!(
                unit,
                ResourceIndexReviewUnitView::Fact {
                    frozen_schema: None,
                    ..
                }
            ) {
                return Err(invalid(
                    "resource_index_review_load_result.frozen_schema",
                    "must include the immutable batch schema for every fact unit",
                ));
            }
        }
        for review in &self.stage1_direct_reviews {
            review.validate()?;
            if review
                .units
                .iter()
                .any(|unit| unit.review_binding.is_none())
            {
                return Err(invalid(
                    "resource_index_review_load_result.stage1_direct_reviews",
                    "must bind every direct unit to the pending review queue",
                ));
            }
        }
        for review in &self.stage1_direct_structure_reviews {
            review.validate()?;
        }
        for invalid_entry in &self.invalid_entries {
            invalid_entry.validate()?;
        }
        if !self.invalid_entries.windows(2).all(|pair| {
            (pair[0].updated_at_unix_ms, pair[0].invalid_id.as_str())
                < (pair[1].updated_at_unix_ms, pair[1].invalid_id.as_str())
        }) {
            return Err(invalid(
                "resource_index_review_load_result.invalid_entries",
                "must be a stable ordered degraded projection",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexReviewSearchResultSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.rank == 0 {
            return Err(invalid(
                "resource_index_review_search_result.rank",
                "must be a positive provider result rank",
            ));
        }
        validate_search_text(
            "resource_index_review_search_result.title",
            &self.title,
            1,
            LLM_WEB_SEARCH_MAX_TITLE_CHARS,
        )?;
        validate_search_text(
            "resource_index_review_search_result.snippet",
            &self.snippet,
            0,
            LLM_WEB_SEARCH_MAX_SNIPPET_CHARS,
        )?;
        validate_search_result_url(&self.url)?;
        if let Some(reason_code) = &self.reason_code {
            validate_namespace(
                "resource_index_review_search_result.reason_code",
                reason_code,
            )?;
        }
        if self.disposition == ResourceIndexReviewSearchResultDisposition::Rejected
            && self.reason_code.is_none()
        {
            return Err(invalid(
                "resource_index_review_search_result.reason_code",
                "must explain every rejected result",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexReviewSearchDiagnostic {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.sequence == 0
            || self.covered_field_ids.is_empty()
            || self.covered_field_ids.len() > RESOURCE_INDEX_FACT_MAX_FIELD_DEFINITIONS
            || !is_sorted_unique(&self.covered_field_ids)
            || self.attempt_count == 0
            || self.attempt_count > RESOURCE_INDEX_REVIEW_MAX_SEARCH_ATTEMPTS
            || self.completed_at_unix_ms == 0
            || self.raw_result_count as usize > LLM_WEB_SEARCH_MAX_RESULTS
            || self.result_summaries.len()
                > RESOURCE_INDEX_REVIEW_MAX_SEARCH_RESULT_SUMMARIES_PER_SEARCH
        {
            return Err(invalid(
                "resource_index_review_search",
                "contains invalid bounds, ordering, or observation metadata",
            ));
        }
        if let Some(item_id) = &self.target_item_id {
            validate_identifier("resource_index_review_search.target_item_id", item_id)?;
        }
        for field_id in &self.covered_field_ids {
            validate_identifier("resource_index_review_search.covered_field_id", field_id)?;
        }
        validate_search_text(
            "resource_index_review_search.query",
            &self.query,
            1,
            LLM_WEB_SEARCH_MAX_QUERY_CHARS,
        )?;
        if let Some(error_code) = &self.last_error_code {
            validate_namespace("resource_index_review_search.last_error_code", error_code)?;
        }
        if self.attempt_count > 1 && self.last_error_code.is_none() {
            return Err(invalid(
                "resource_index_review_search.last_error_code",
                "must retain the last transient error after a retry",
            ));
        }
        if !matches!(
            (self.kind, self.query_origin),
            (
                ResourceIndexReviewSearchKind::Broad,
                ResourceIndexReviewSearchQueryOrigin::ModelPlanned
                    | ResourceIndexReviewSearchQueryOrigin::DeterministicFallback
                    | ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
            ) | (
                ResourceIndexReviewSearchKind::Targeted,
                ResourceIndexReviewSearchQueryOrigin::TargetedFollowup
                    | ResourceIndexReviewSearchQueryOrigin::LegacyUnknown
            )
        ) {
            return Err(invalid(
                "resource_index_review_search.query_origin",
                "must match the broad or targeted search kind",
            ));
        }

        let counted_results = self
            .evidence_accepted_result_count
            .checked_add(self.rejected_result_count)
            .ok_or_else(|| {
                invalid(
                    "resource_index_review_search.result_counts",
                    "must not overflow",
                )
            })?;
        let summarized_results = u32::try_from(self.result_summaries.len())
            .ok()
            .and_then(|retained| retained.checked_add(self.omitted_result_summary_count))
            .ok_or_else(|| {
                invalid(
                    "resource_index_review_search.result_summaries",
                    "must not overflow",
                )
            })?;
        if counted_results != self.raw_result_count || summarized_results != self.raw_result_count {
            return Err(invalid(
                "resource_index_review_search.result_counts",
                "must account for every provider result exactly once",
            ));
        }

        let mut urls = BTreeSet::new();
        let mut previous_rank = 0;
        let mut retained_accepted = 0_u32;
        let mut retained_rejected = 0_u32;
        for result in &self.result_summaries {
            result.validate()?;
            if result.rank <= previous_rank
                || result.rank > self.raw_result_count
                || !urls.insert(result.url.as_str())
            {
                return Err(invalid(
                    "resource_index_review_search.result_summaries",
                    "must contain ordered unique summaries from the provider result set",
                ));
            }
            previous_rank = result.rank;
            match result.disposition {
                ResourceIndexReviewSearchResultDisposition::EvidenceAccepted => {
                    retained_accepted += 1;
                }
                ResourceIndexReviewSearchResultDisposition::Rejected => {
                    retained_rejected += 1;
                }
            }
        }
        if retained_accepted > self.evidence_accepted_result_count
            || retained_rejected > self.rejected_result_count
        {
            return Err(invalid(
                "resource_index_review_search.result_summaries",
                "must agree with the aggregate relevance counts",
            ));
        }
        if self.relevance_mode == ResourceIndexReviewSearchRelevanceMode::LegacyUnchecked
            && (self.rejected_result_count != 0
                || self.result_summaries.iter().any(|result| {
                    result.disposition == ResourceIndexReviewSearchResultDisposition::Rejected
                })
                || self.outcome == ResourceIndexReviewSearchOutcome::AllResultsRejected)
        {
            return Err(invalid(
                "resource_index_review_search.relevance_mode",
                "cannot claim rejection when relevance was not evaluated",
            ));
        }

        match self.outcome {
            ResourceIndexReviewSearchOutcome::EvidenceFound
                if self.provider.is_some()
                    && self.raw_result_count > 0
                    && self.evidence_accepted_result_count > 0 => {}
            ResourceIndexReviewSearchOutcome::NoResults
                if self.provider.is_some()
                    && self.raw_result_count == 0
                    && self.result_summaries.is_empty()
                    && self.omitted_result_summary_count == 0
                    && !self.provider_truncated => {}
            ResourceIndexReviewSearchOutcome::AllResultsRejected
                if self.provider.is_some()
                    && self.relevance_mode == ResourceIndexReviewSearchRelevanceMode::Evaluated
                    && self.raw_result_count > 0
                    && self.evidence_accepted_result_count == 0
                    && self.rejected_result_count == self.raw_result_count => {}
            ResourceIndexReviewSearchOutcome::SearchFailed
                if self.attempt_count == RESOURCE_INDEX_REVIEW_MAX_SEARCH_ATTEMPTS
                    && self.last_error_code.is_some()
                    && self.raw_result_count == 0
                    && self.result_summaries.is_empty()
                    && self.omitted_result_summary_count == 0
                    && !self.provider_truncated => {}
            _ => {
                return Err(invalid(
                    "resource_index_review_search.outcome",
                    "must agree with provider, retry, and relevance evidence",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexReviewSearchDiagnostics {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_review_search_diagnostics.origin_run_id",
            &self.origin_run_id,
        )?;
        if !valid_sha256(&self.source_fingerprint_sha256)
            || self.total_search_count > RESOURCE_INDEX_REVIEW_MAX_TOTAL_SEARCHES
            || self.searches.len() > RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS
            || u32::try_from(self.searches.len())
                .ok()
                .and_then(|retained| retained.checked_add(self.omitted_search_count))
                != Some(self.total_search_count)
            || !self
                .searches
                .windows(2)
                .all(|pair| pair[0].sequence < pair[1].sequence)
            || self
                .searches
                .iter()
                .any(|search| search.sequence == 0 || search.sequence > self.total_search_count)
        {
            return Err(invalid(
                "resource_index_review_search_diagnostics",
                "must be a bounded ordered and fully accounted search projection",
            ));
        }
        for search in &self.searches {
            search.validate()?;
        }
        let encoded = serde_json::to_vec(self)
            .map_err(|_| invalid("resource_index_review_search_diagnostics", "must serialize"))?;
        if encoded.len() > RESOURCE_INDEX_REVIEW_MAX_SEARCH_DIAGNOSTICS_BYTES {
            return Err(invalid(
                "resource_index_review_search_diagnostics",
                "exceeds the diagnostic byte limit",
            ));
        }
        Ok(())
    }

    pub fn validate_against(
        &self,
        review_unit: &ResourceIndexFactReviewUnit,
        fact_snapshot: &ResourceIndexFactSnapshot,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self.origin_run_id != review_unit.origin_run_id
            || self.source_fingerprint_sha256 != review_unit.source_fingerprint_sha256
            || self.source_fingerprint_sha256 != fact_snapshot.source_fingerprint_sha256
        {
            return Err(invalid(
                "resource_index_review_search_diagnostics.binding",
                "must bind the exact fact run and source fingerprint",
            ));
        }
        let required_facts = fact_snapshot
            .required_facts
            .iter()
            .map(|key| (key.item_id.as_deref(), key.field_id.as_str()))
            .collect::<BTreeSet<_>>();
        for search in &self.searches {
            if search.completed_at_unix_ms > review_unit.completed_at_unix_ms
                || search
                    .target_item_id
                    .as_ref()
                    .is_some_and(|item_id| review_unit.item_ids.binary_search(item_id).is_err())
                || search.covered_field_ids.iter().any(|field_id| {
                    !required_facts.contains(&(search.target_item_id.as_deref(), field_id.as_str()))
                })
            {
                return Err(invalid(
                    "resource_index_review_search_diagnostics.binding",
                    "must target only fields and items owned by the completed fact unit",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexReviewFactSchemaView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.field_contracts.is_empty()
            || self.field_contracts.len() > RESOURCE_INDEX_FACT_MAX_FIELD_DEFINITIONS
            || !self
                .field_contracts
                .windows(2)
                .all(|pair| pair[0].field_id < pair[1].field_id)
            || self.classification_options.len() > RESOURCE_INDEX_MAX_CLASSIFICATION_DEFINITIONS
            || !self
                .classification_options
                .windows(2)
                .all(|pair| pair[0].classification_id < pair[1].classification_id)
        {
            return Err(invalid(
                "resource_index_review_fact_schema",
                "must contain bounded ordered unique frozen field and classification definitions",
            ));
        }
        for field in &self.field_contracts {
            field.validate()?;
        }
        for classification in &self.classification_options {
            classification.validate()?;
        }
        Ok(())
    }
}

impl ResourceIndexReviewFactFieldContractView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_review_fact_field.field_id", &self.field_id)?;
        validate_review_text(
            "resource_index_review_fact_field.display_name",
            &self.display_name,
            256,
        )?;
        validate_review_text(
            "resource_index_review_fact_field.explanation",
            &self.explanation,
            4_096,
        )?;
        validate_review_text(
            "resource_index_review_fact_field.filling_requirement",
            &self.filling_requirement,
            8_192,
        )?;
        if self.maximum_values == 0
            || self.minimum_values > self.maximum_values
            || self.maximum_values > RESOURCE_INDEX_PIPELINE_MAX_FIELD_VALUES
            || (self.cardinality == ResourceIndexPipelineFieldCardinality::Single
                && self.maximum_values != 1)
            || self.options.len() > usize::from(RESOURCE_INDEX_PIPELINE_MAX_FIELD_VALUES)
        {
            return Err(invalid(
                "resource_index_review_fact_field",
                "must preserve a bounded valid field shape",
            ));
        }
        let mut unique_options = BTreeSet::new();
        for option in &self.options {
            validate_review_text("resource_index_review_fact_field.option", option, 4_096)?;
            if !unique_options.insert(option.as_str()) {
                return Err(invalid(
                    "resource_index_review_fact_field.options",
                    "must not contain duplicate options",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexReviewClassificationOptionView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_review_classification.classification_id",
            &self.classification_id,
        )?;
        validate_review_text(
            "resource_index_review_classification.display_name",
            &self.display_name,
            256,
        )?;
        validate_review_text(
            "resource_index_review_classification.explanation",
            &self.explanation,
            4_096,
        )?;
        match (&self.pipeline_id, self.pipeline_version) {
            (None, None) => Ok(()),
            (Some(pipeline_id), Some(version)) if version > 0 => validate_identifier(
                "resource_index_review_classification.pipeline_id",
                pipeline_id,
            ),
            _ => Err(invalid(
                "resource_index_review_classification.pipeline_binding",
                "must omit or include one complete positive pipeline binding",
            )),
        }
    }
}

impl ResourceIndexReviewUnitView {
    #[must_use]
    pub fn entry_id(&self) -> &str {
        match self {
            Self::Fact { entry_id, .. } | Self::Boundary { entry_id, .. } => entry_id,
        }
    }

    #[must_use]
    pub fn unit_id(&self) -> &str {
        match self {
            Self::Fact { unit_id, .. } | Self::Boundary { unit_id, .. } => unit_id,
        }
    }

    #[must_use]
    pub fn payload_sha256(&self) -> &str {
        match self {
            Self::Fact { payload_sha256, .. } | Self::Boundary { payload_sha256, .. } => {
                payload_sha256
            }
        }
    }

    #[must_use]
    pub fn completed_at_unix_ms(&self) -> u64 {
        match self {
            Self::Fact {
                completed_at_unix_ms,
                ..
            }
            | Self::Boundary {
                completed_at_unix_ms,
                ..
            } => *completed_at_unix_ms,
        }
    }

    fn sort_key(&self) -> (u64, &str, &str) {
        (self.completed_at_unix_ms(), self.entry_id(), self.unit_id())
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_review_binding(self.entry_id(), self.unit_id(), self.payload_sha256())?;
        match self {
            Self::Fact {
                entry_id,
                unit_id,
                automatic_payload_sha256,
                package_name,
                completed_at_unix_ms,
                review_unit,
                items,
                fact_snapshot,
                search_diagnostics,
                frozen_schema,
                review_draft,
                ..
            } => {
                validate_package_name(package_name)?;
                review_unit.validate()?;
                fact_snapshot.validate()?;
                if !valid_sha256(automatic_payload_sha256)
                    || *completed_at_unix_ms == 0
                    || unit_id != &review_unit.unit_id
                    || *completed_at_unix_ms != review_unit.completed_at_unix_ms
                    || review_unit.status != ResourceIndexFactReviewUnitStatus::Pending
                    || review_unit.reviewed_at_unix_ms.is_some()
                    || !fact_snapshot.requires_review
                    || items.is_empty()
                    || items.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
                    || items
                        .windows(2)
                        .any(|pair| pair[0].item_id >= pair[1].item_id)
                    || items
                        .iter()
                        .map(|item| item.item_id.as_str())
                        .ne(review_unit.item_ids.iter().map(String::as_str))
                    || fact_snapshot
                        .item_ids
                        .iter()
                        .map(String::as_str)
                        .ne(review_unit.item_ids.iter().map(String::as_str))
                    || review_unit.unit_fact_sha256
                        != fact_snapshot.canonical_item_subset_sha256(&review_unit.item_ids)?
                {
                    return Err(invalid(
                        "resource_index_review_unit_view.fact",
                        "must be the complete pending fact unit",
                    ));
                }
                for item in items {
                    item.validate()?;
                }
                if let Some(diagnostics) = search_diagnostics {
                    diagnostics.validate_against(review_unit, fact_snapshot)?;
                }
                if let Some(schema) = frozen_schema {
                    schema.validate()?;
                }
                if let Some(draft) = review_draft {
                    draft.validate()?;
                    if draft.entry_id != *entry_id
                        || draft.unit_id != *unit_id
                        || draft.item_ids != review_unit.item_ids
                        || draft.base_automatic_payload_sha256 != *automatic_payload_sha256
                    {
                        return Err(invalid(
                            "resource_index_review_unit_view.fact.review_draft",
                            "must bind the exact projected automatic review base",
                        ));
                    }
                }
            }
            Self::Boundary {
                entry_id,
                unit_id,
                automatic_payload_sha256,
                package_name,
                completed_at_unix_ms,
                review_entries,
                review_draft,
                ..
            } => {
                validate_package_name(package_name)?;
                if !valid_sha256(automatic_payload_sha256)
                    || *completed_at_unix_ms == 0
                    || review_entries.is_empty()
                    || review_entries.len() > RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES
                    || !review_entries
                        .windows(2)
                        .all(|pair| pair[0].review_id < pair[1].review_id)
                {
                    return Err(invalid(
                        "resource_index_review_unit_view.boundary",
                        "must contain one bounded ordered boundary review",
                    ));
                }
                for entry in review_entries {
                    entry.validate()?;
                }
                if let Some(draft) = review_draft {
                    draft.validate()?;
                    if draft.entry_id != *entry_id
                        || draft.unit_id != *unit_id
                        || draft.base_automatic_payload_sha256 != *automatic_payload_sha256
                    {
                        return Err(invalid(
                            "resource_index_review_unit_view.boundary.review_draft",
                            "must bind the exact projected automatic review base",
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl ResourceIndexReviewSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if (self.units.is_empty() && self.stage1_direct_decisions.is_empty())
            || self
                .units
                .len()
                .checked_add(self.stage1_direct_decisions.len())
                .is_none_or(|count| count > RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS)
            || !self
                .units
                .windows(2)
                .all(|pair| pair[0].sort_key() < pair[1].sort_key())
            || !self.stage1_direct_decisions.windows(2).all(|pair| {
                (pair[0].entry_id.as_str(), pair[0].unit_id.as_str())
                    < (pair[1].entry_id.as_str(), pair[1].unit_id.as_str())
            })
        {
            return Err(invalid(
                "resource_index_review_save_request",
                "must contain bounded ordered unique unit decisions",
            ));
        }
        for unit in &self.units {
            unit.validate()?;
        }
        for decision in &self.stage1_direct_decisions {
            decision.validate()?;
        }
        Ok(())
    }
}

impl ResourceIndexReviewUnitSaveDecision {
    fn sort_key(&self) -> (&str, &str) {
        (&self.entry_id, &self.unit_id)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_review_binding(&self.entry_id, &self.unit_id, &self.payload_sha256)?;
        self.decision.validate()
    }

    pub fn validate_against_view(
        &self,
        view: &ResourceIndexReviewUnitView,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        view.validate()?;
        if self.entry_id != view.entry_id()
            || self.unit_id != view.unit_id()
            || self.payload_sha256 != view.payload_sha256()
            || !matches!(
                (&self.decision, view),
                (
                    ResourceIndexReviewDecision::Fact(_),
                    ResourceIndexReviewUnitView::Fact { .. }
                ) | (
                    ResourceIndexReviewDecision::Boundary(_),
                    ResourceIndexReviewUnitView::Boundary { .. }
                )
            )
        {
            return Err(invalid(
                "resource_index_review_unit_save_decision",
                "must bind the exact loaded unit kind and payload digest",
            ));
        }
        if let (
            ResourceIndexReviewDecision::Boundary(decision),
            ResourceIndexReviewUnitView::Boundary { review_entries, .. },
        ) = (&self.decision, view)
        {
            decision.validate_against_entries(review_entries)?;
        }
        Ok(())
    }
}

impl ResourceIndexReviewDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Fact(decision) => decision.validate(),
            Self::Boundary(decision) => decision.validate(),
        }
    }
}

impl ResourceIndexReviewFactDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let patch_count = self
            .field_overrides
            .len()
            .checked_add(self.classification_overrides.len())
            .and_then(|count| count.checked_add(self.item_instruction_updates.len()))
            .ok_or_else(|| {
                invalid(
                    "resource_index_review_fact_decision",
                    "contains too many patches",
                )
            })?;
        if (self.structure_action.is_some()
            && (patch_count != 0 || self.review_acknowledgements.is_some()))
            || patch_count
                > crate::RESOURCE_INDEX_FACT_MAX_ENTRIES
                    + RESOURCE_INDEX_FACT_MAX_ITEMS.saturating_mul(2)
            || !self.field_overrides.windows(2).all(|pair| {
                (
                    pair[0].item_id.as_deref().unwrap_or_default(),
                    pair[0].field_id.as_str(),
                ) < (
                    pair[1].item_id.as_deref().unwrap_or_default(),
                    pair[1].field_id.as_str(),
                )
            })
            || !self
                .classification_overrides
                .windows(2)
                .all(|pair| pair[0].item_id < pair[1].item_id)
            || !self
                .item_instruction_updates
                .windows(2)
                .all(|pair| pair[0].item_id < pair[1].item_id)
        {
            return Err(invalid(
                "resource_index_review_fact_decision",
                "contains unordered, duplicate, or excessive patches",
            ));
        }
        if let Some(action) = &self.structure_action {
            action.validate()?;
        }
        if let Some(acknowledgements) = &self.review_acknowledgements {
            acknowledgements.validate()?;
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

impl ResourceIndexReviewFactDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_review_fact_draft.entry_id", &self.entry_id)?;
        validate_identifier("resource_index_review_fact_draft.unit_id", &self.unit_id)?;
        if !valid_sha256(&self.base_automatic_payload_sha256)
            || self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self.item_ids.windows(2).any(|pair| pair[0] >= pair[1])
            || self.updated_at_unix_ms == 0
            || self.decision.structure_action.is_some()
            || self.decision.field_overrides.is_empty()
                && self.decision.classification_overrides.is_empty()
                && self.decision.item_instruction_updates.is_empty()
                && self.cleared_field_keys.is_empty()
                && self.cleared_classification_item_ids.is_empty()
                && self.review_acknowledgements.is_none()
            || self
                .decision
                .field_overrides
                .iter()
                .any(|patch| patch.replacement.is_none())
            || self
                .decision
                .classification_overrides
                .iter()
                .any(|patch| patch.replacement.is_none())
            || self
                .cleared_field_keys
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || self
                .cleared_classification_item_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "resource_index_review_fact_draft",
                "must bind one non-empty non-structural draft to an immutable automatic base",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("resource_index_review_fact_draft.item_id", item_id)?;
        }
        self.decision.validate()?;
        if self.decision.review_acknowledgements.is_some()
            || self
                .review_acknowledgements
                .as_ref()
                .is_some_and(|acknowledgements| {
                    acknowledgements
                        .confirmed_standalone_item_ids
                        .iter()
                        .any(|item_id| {
                            self.item_ids
                                .binary_search_by(|candidate| {
                                    candidate.as_str().cmp(item_id.as_str())
                                })
                                .is_err()
                        })
                })
        {
            return Err(invalid(
                "resource_index_review_fact_draft.review_acknowledgements",
                "must address only standalone members of its complete review unit",
            ));
        }
        let contains_item = |item_id: &str| {
            self.item_ids
                .binary_search_by(|candidate| candidate.as_str().cmp(item_id))
                .is_ok()
        };
        if self.decision.field_overrides.iter().any(|patch| {
            patch
                .item_id
                .as_deref()
                .is_some_and(|item_id| !contains_item(item_id))
        }) || self
            .decision
            .classification_overrides
            .iter()
            .any(|patch| !contains_item(&patch.item_id))
            || self
                .decision
                .item_instruction_updates
                .iter()
                .any(|patch| !contains_item(&patch.item_id))
            || self.cleared_field_keys.iter().any(|key| {
                key.validate().is_err()
                    || key
                        .item_id
                        .as_deref()
                        .is_some_and(|item_id| !contains_item(item_id))
                    || self
                        .decision
                        .field_overrides
                        .iter()
                        .any(|patch| patch.item_id == key.item_id && patch.field_id == key.field_id)
            })
            || self.cleared_classification_item_ids.iter().any(|item_id| {
                validate_identifier("resource_index_review_fact_draft.item_id", item_id).is_err()
                    || !contains_item(item_id)
                    || self
                        .decision
                        .classification_overrides
                        .iter()
                        .any(|patch| patch.item_id == *item_id)
            })
        {
            return Err(invalid(
                "resource_index_review_fact_draft",
                "may address only members of its complete review unit",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexReviewFactAcknowledgements {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.confirmed_standalone_item_ids.is_empty() && !self.package_facts_confirmed
            || self.confirmed_standalone_item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self
                .confirmed_standalone_item_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "resource_index_review_fact_acknowledgements",
                "must contain a bounded ordered set or one package acknowledgement",
            ));
        }
        for item_id in &self.confirmed_standalone_item_ids {
            validate_identifier(
                "resource_index_review_fact_acknowledgements.item_id",
                item_id,
            )?;
        }
        Ok(())
    }
}

impl ResourceIndexReviewBoundaryDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_review_boundary_draft.entry_id",
            &self.entry_id,
        )?;
        validate_identifier(
            "resource_index_review_boundary_draft.unit_id",
            &self.unit_id,
        )?;
        if !valid_sha256(&self.base_automatic_payload_sha256)
            || self.updated_at_unix_ms == 0
            || !self.decision.reject_item_ids.is_empty()
            || !self.decision.merge_containing_groups.is_empty()
            || self
                .decision
                .expand_directories
                .iter()
                .any(|patch| patch.review_id.is_none() || patch.item_id.is_some())
        {
            return Err(invalid(
                "resource_index_review_boundary_draft",
                "must bind non-empty partial review-entry choices to one automatic base",
            ));
        }
        self.decision.validate()
    }
}

impl ResourceIndexReviewFactStructureAction {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::DiscardPendingUnit => {}
            Self::ExpandItemsOneLevel { item_ids } => {
                if item_ids.is_empty()
                    || item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
                    || item_ids.windows(2).any(|pair| pair[0] >= pair[1])
                {
                    return Err(invalid(
                        "resource_index_review_fact_structure_action.item_ids",
                        "must be one sorted unique bounded set",
                    ));
                }
                for item_id in item_ids {
                    validate_identifier(
                        "resource_index_review_fact_structure_action.item_id",
                        item_id,
                    )?;
                }
            }
            Self::CollapseContainingGroup => {}
        }
        Ok(())
    }
}

impl ResourceIndexReviewBoundaryDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let operation_count = self
            .resolve_boundaries
            .len()
            .checked_add(self.expand_directories.len())
            .and_then(|count| count.checked_add(self.reject_item_ids.len()))
            .and_then(|count| count.checked_add(self.merge_containing_groups.len()))
            .ok_or_else(|| {
                invalid(
                    "resource_index_review_boundary_decision",
                    "contains too many operations",
                )
            })?;
        if operation_count == 0
            || operation_count > RESOURCE_INDEX_REVIEW_MAX_BOUNDARY_OPERATIONS
            || !self
                .resolve_boundaries
                .windows(2)
                .all(|pair| pair[0].boundary_relative_path < pair[1].boundary_relative_path)
            || !self
                .expand_directories
                .windows(2)
                .all(|pair| pair[0].boundary_relative_path < pair[1].boundary_relative_path)
            || !is_sorted_unique(&self.reject_item_ids)
            || !self.merge_containing_groups.windows(2).all(|pair| {
                pair[0].parent_boundary_relative_path < pair[1].parent_boundary_relative_path
            })
        {
            return Err(invalid(
                "resource_index_review_boundary_decision",
                "must contain bounded ordered unique structure operations",
            ));
        }

        let mut claimed_item_ids = BTreeSet::new();
        let mut claimed_boundaries = BTreeSet::new();
        let mut claimed_review_ids = BTreeSet::new();
        for patch in &self.resolve_boundaries {
            patch.validate()?;
            if !claimed_review_ids.insert(patch.review_id.as_str())
                || !claim_non_overlapping_boundary(
                    &mut claimed_boundaries,
                    &patch.boundary_relative_path,
                )
            {
                return Err(overlapping_structure_operation());
            }
        }
        for patch in &self.expand_directories {
            patch.validate()?;
            if !claim_non_overlapping_boundary(
                &mut claimed_boundaries,
                &patch.boundary_relative_path,
            ) || patch
                .review_id
                .as_ref()
                .is_some_and(|review_id| !claimed_review_ids.insert(review_id.as_str()))
                || patch
                    .item_id
                    .as_ref()
                    .is_some_and(|item_id| !claimed_item_ids.insert(item_id.as_str()))
            {
                return Err(overlapping_structure_operation());
            }
        }
        for item_id in &self.reject_item_ids {
            validate_identifier(
                "resource_index_review_boundary_decision.reject_item_id",
                item_id,
            )?;
            if !claimed_item_ids.insert(item_id.as_str()) {
                return Err(overlapping_structure_operation());
            }
        }
        for patch in &self.merge_containing_groups {
            patch.validate()?;
            if !claim_non_overlapping_boundary(
                &mut claimed_boundaries,
                &patch.parent_boundary_relative_path,
            ) || patch
                .child_item_ids
                .iter()
                .any(|item_id| !claimed_item_ids.insert(item_id.as_str()))
            {
                return Err(overlapping_structure_operation());
            }
        }
        Ok(())
    }

    /// A boundary unit is indivisible: every red review entry must have exactly
    /// one keep/exclude or expand decision before the unit may leave the queue.
    pub fn validate_against_entries(
        &self,
        entries: &[ResourceIndexBoundaryReviewEntry],
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if entries.is_empty()
            || entries.len() > RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES
            || !entries
                .windows(2)
                .all(|pair| pair[0].review_id < pair[1].review_id)
        {
            return Err(invalid(
                "resource_index_review_boundary_decision",
                "requires a valid complete review-entry set",
            ));
        }
        let expected = entries
            .iter()
            .map(|entry| {
                (
                    entry.review_id.as_str(),
                    entry.boundary_relative_path.as_str(),
                )
            })
            .collect::<BTreeSet<_>>();
        let resolved = self
            .resolve_boundaries
            .iter()
            .map(|patch| {
                (
                    patch.review_id.as_str(),
                    patch.boundary_relative_path.as_str(),
                )
            })
            .chain(self.expand_directories.iter().filter_map(|patch| {
                patch
                    .review_id
                    .as_deref()
                    .map(|review_id| (review_id, patch.boundary_relative_path.as_str()))
            }))
            .collect::<BTreeSet<_>>();
        if expected != resolved {
            return Err(invalid(
                "resource_index_review_boundary_decision",
                "must resolve every boundary review entry exactly once",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexReviewUnitSaveOutcome {
    fn sort_key(&self) -> (&str, &str) {
        (&self.entry_id, &self.unit_id)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_review_binding(&self.entry_id, &self.unit_id, &self.payload_sha256)?;
        match (self.status, self.code.as_deref()) {
            (
                ResourceIndexReviewUnitSaveStatus::Published
                | ResourceIndexReviewUnitSaveStatus::Discarded
                | ResourceIndexReviewUnitSaveStatus::Transitioned,
                None,
            ) => Ok(()),
            (
                ResourceIndexReviewUnitSaveStatus::Published
                | ResourceIndexReviewUnitSaveStatus::Discarded
                | ResourceIndexReviewUnitSaveStatus::Transitioned,
                Some(_),
            )
            | (
                ResourceIndexReviewUnitSaveStatus::RemainsPending
                | ResourceIndexReviewUnitSaveStatus::Conflict
                | ResourceIndexReviewUnitSaveStatus::Failed,
                None,
            ) => Err(invalid(
                "resource_index_review_unit_save_outcome.code",
                "must be absent only for successful publication, discard, or boundary transition",
            )),
            (_, Some(code)) => {
                validate_identifier("resource_index_review_unit_save_outcome.code", code)
            }
        }
    }
}

impl ResourceIndexReviewSaveResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if (self.outcomes.is_empty() && self.stage1_direct_outcomes.is_empty())
            || self
                .outcomes
                .len()
                .checked_add(self.stage1_direct_outcomes.len())
                .is_none_or(|count| count > RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS)
            || self.review_complete != (self.remaining_unit_count == 0)
            || !self
                .outcomes
                .windows(2)
                .all(|pair| pair[0].sort_key() < pair[1].sort_key())
            || !self
                .stage1_direct_outcomes
                .windows(2)
                .all(|pair| pair[0].sort_key() < pair[1].sort_key())
        {
            return Err(invalid(
                "resource_index_review_save_result",
                "must contain ordered unit outcomes and an authoritative remaining count",
            ));
        }
        for outcome in &self.outcomes {
            outcome.validate()?;
        }
        for outcome in &self.stage1_direct_outcomes {
            outcome.validate()?;
        }
        Ok(())
    }

    pub fn validate_against(
        &self,
        request: &ResourceIndexReviewSaveRequest,
    ) -> Result<(), ContractValidationError> {
        request.validate()?;
        self.validate()?;
        if request.units.len() != self.outcomes.len()
            || request
                .units
                .iter()
                .zip(&self.outcomes)
                .any(|(decision, outcome)| {
                    decision.entry_id != outcome.entry_id
                        || decision.unit_id != outcome.unit_id
                        || decision.payload_sha256 != outcome.payload_sha256
                })
            || request.stage1_direct_decisions.len() != self.stage1_direct_outcomes.len()
            || request
                .stage1_direct_decisions
                .iter()
                .zip(&self.stage1_direct_outcomes)
                .any(|(decision, outcome)| {
                    decision.entry_id != outcome.entry_id
                        || decision.unit_id != outcome.unit_id
                        || decision.payload_sha256 != outcome.payload_sha256
                })
        {
            return Err(invalid(
                "resource_index_review_save_result",
                "must return exactly one outcome for every submitted unit",
            ));
        }
        Ok(())
    }
}

fn validate_review_binding(
    entry_id: &str,
    unit_id: &str,
    payload_sha256: &str,
) -> Result<(), ContractValidationError> {
    validate_identifier("resource_index_review.entry_id", entry_id)?;
    validate_identifier("resource_index_review.unit_id", unit_id)?;
    if !valid_sha256(payload_sha256) {
        return Err(invalid(
            "resource_index_review.payload_sha256",
            "must be a lowercase SHA-256 digest",
        ));
    }
    Ok(())
}

fn validate_package_name(package_name: &str) -> Result<(), ContractValidationError> {
    if package_name.trim().is_empty() || package_name.len() > 1_024 || package_name.contains('\0') {
        return Err(invalid(
            "resource_index_review.package_name",
            "must be bounded non-empty display text",
        ));
    }
    Ok(())
}

fn validate_review_text(
    field: &'static str,
    value: &str,
    maximum_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > maximum_bytes || value.contains('\0') {
        return Err(invalid(field, "must be bounded non-empty display text"));
    }
    Ok(())
}

fn validate_search_text(
    field: &'static str,
    value: &str,
    minimum_chars: usize,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if value.trim() != value
        || chars < minimum_chars
        || chars > maximum_chars
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return Err(invalid(field, "contains invalid or out-of-range text"));
    }
    Ok(())
}

fn validate_search_result_url(value: &str) -> Result<(), ContractValidationError> {
    if value.trim() != value
        || value.chars().count() > LLM_WEB_SEARCH_MAX_URL_CHARS
        || value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(invalid(
            "resource_index_review_search_result.url",
            "contains invalid or out-of-range text",
        ));
    }
    let remainder = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .ok_or_else(|| {
            invalid(
                "resource_index_review_search_result.url",
                "must use an HTTP(S) public result URL",
            )
        })?;
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.starts_with(':') {
        return Err(invalid(
            "resource_index_review_search_result.url",
            "must not contain credentials or an empty host",
        ));
    }
    Ok(())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_sorted_unique(values: &[String]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

fn claim_non_overlapping_boundary<'a>(claimed: &mut BTreeSet<&'a str>, candidate: &'a str) -> bool {
    if claimed
        .iter()
        .any(|existing| boundary_paths_overlap(existing, candidate))
    {
        return false;
    }
    claimed.insert(candidate)
}

fn boundary_paths_overlap(left: &str, right: &str) -> bool {
    left == "."
        || right == "."
        || left == right
        || left
            .strip_prefix(right)
            .is_some_and(|suffix| suffix.starts_with('/'))
        || right
            .strip_prefix(left)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn overlapping_structure_operation() -> ContractValidationError {
    invalid(
        "resource_index_review_boundary_decision",
        "contains overlapping structure operations",
    )
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ResourceIndexBoundaryResolution, ResourceIndexFactKey};

    fn binding(decision: ResourceIndexReviewDecision) -> ResourceIndexReviewUnitSaveDecision {
        ResourceIndexReviewUnitSaveDecision {
            entry_id: "entry-1".to_owned(),
            unit_id: "unit-1".to_owned(),
            payload_sha256: "a".repeat(64),
            decision,
        }
    }

    fn review_entry() -> ResourceIndexBoundaryReviewEntry {
        ResourceIndexBoundaryReviewEntry {
            review_id: "review-1".to_owned(),
            boundary_relative_path: "artbooks".to_owned(),
            containing_group: None,
            source_label: Some("artbooks".to_owned()),
            reason: "ambiguous container".to_owned(),
        }
    }

    fn search_diagnostic() -> ResourceIndexReviewSearchDiagnostic {
        ResourceIndexReviewSearchDiagnostic {
            sequence: 1,
            target_item_id: Some("item-1".to_owned()),
            kind: ResourceIndexReviewSearchKind::Broad,
            query_origin: ResourceIndexReviewSearchQueryOrigin::ModelPlanned,
            covered_field_ids: vec!["identity.title".to_owned()],
            query: "CPU-Z official product".to_owned(),
            provider: Some(LlmWebSearchProvider::So360Html),
            outcome: ResourceIndexReviewSearchOutcome::EvidenceFound,
            relevance_mode: ResourceIndexReviewSearchRelevanceMode::Evaluated,
            attempt_count: 1,
            last_error_code: None,
            completed_at_unix_ms: 10,
            provider_truncated: false,
            raw_result_count: 1,
            evidence_accepted_result_count: 1,
            rejected_result_count: 0,
            omitted_result_summary_count: 0,
            result_summaries: vec![ResourceIndexReviewSearchResultSummary {
                rank: 1,
                title: "CPU-Z | Softwares | CPUID".to_owned(),
                url: "https://www.cpuid.com/softwares/cpu-z.html".to_owned(),
                snippet: "CPU-Z is published by CPUID, founded in France by Franck Delattre."
                    .to_owned(),
                disposition: ResourceIndexReviewSearchResultDisposition::EvidenceAccepted,
                reason_code: None,
            }],
        }
    }

    #[test]
    fn search_diagnostic_accounts_for_results_and_relevance_explicitly() {
        let diagnostic = search_diagnostic();
        diagnostic.validate().expect("valid evidence diagnostic");

        let mut rejected = diagnostic.clone();
        rejected.outcome = ResourceIndexReviewSearchOutcome::AllResultsRejected;
        rejected.evidence_accepted_result_count = 0;
        rejected.rejected_result_count = 1;
        rejected.result_summaries[0].disposition =
            ResourceIndexReviewSearchResultDisposition::Rejected;
        assert_eq!(
            rejected
                .validate()
                .expect_err("rejected summary needs a reason")
                .field(),
            "resource_index_review_search_result.reason_code"
        );
        rejected.result_summaries[0].reason_code = Some("resource_search.off_topic".to_owned());
        rejected
            .validate()
            .expect("evaluated rejection retains a reason");

        let mut legacy_rejection = rejected;
        legacy_rejection.relevance_mode = ResourceIndexReviewSearchRelevanceMode::LegacyUnchecked;
        assert!(legacy_rejection.validate().is_err());

        let mut failed = diagnostic;
        failed.provider = None;
        failed.outcome = ResourceIndexReviewSearchOutcome::SearchFailed;
        failed.attempt_count = RESOURCE_INDEX_REVIEW_MAX_SEARCH_ATTEMPTS;
        failed.last_error_code = Some("resource_search.provider_failed".to_owned());
        failed.raw_result_count = 0;
        failed.evidence_accepted_result_count = 0;
        failed.result_summaries.clear();
        failed.validate().expect("bounded exhausted search failure");

        let mut oversized_snippet = search_diagnostic();
        oversized_snippet.result_summaries[0].snippet =
            "x".repeat(LLM_WEB_SEARCH_MAX_SNIPPET_CHARS + 1);
        assert_eq!(
            oversized_snippet
                .validate()
                .expect_err("provider snippet remains bounded")
                .field(),
            "resource_index_review_search_result.snippet"
        );
    }

    #[test]
    fn historical_search_summary_without_snippet_remains_compatible() {
        let mut encoded =
            serde_json::to_value(search_diagnostic()).expect("diagnostic should encode");
        encoded["result_summaries"][0]
            .as_object_mut()
            .expect("result summary object")
            .remove("snippet");

        let decoded: ResourceIndexReviewSearchDiagnostic =
            serde_json::from_value(encoded).expect("pre-snippet diagnostic remains readable");
        assert!(decoded.result_summaries[0].snippet.is_empty());
        decoded.validate().expect("empty legacy snippet is valid");
        assert!(
            serde_json::to_value(decoded)
                .expect("legacy diagnostic should re-encode")
                ["result_summaries"][0]
                .get("snippet")
                .is_none(),
            "an absent legacy snippet remains absent from its canonical JSON"
        );
    }

    #[test]
    fn empty_fact_patch_is_an_explicit_valid_confirmation() {
        let decision = ResourceIndexReviewFactDecision {
            structure_action: None,
            field_overrides: Vec::new(),
            classification_overrides: Vec::new(),
            item_instruction_updates: Vec::new(),
            review_acknowledgements: None,
        };
        assert!(decision.validate().is_ok());

        let request = ResourceIndexReviewSaveRequest {
            units: vec![binding(ResourceIndexReviewDecision::Fact(decision))],
            stage1_direct_decisions: Vec::new(),
        };
        assert!(request.validate().is_ok());
    }

    #[test]
    fn fact_structure_action_is_exclusive_and_covers_one_atomic_selection() {
        let action = ResourceIndexReviewFactStructureAction::ExpandItemsOneLevel {
            item_ids: vec!["item-1".to_owned(), "item-2".to_owned()],
        };
        let structural = ResourceIndexReviewFactDecision {
            structure_action: Some(action.clone()),
            field_overrides: Vec::new(),
            classification_overrides: Vec::new(),
            item_instruction_updates: Vec::new(),
            review_acknowledgements: None,
        };
        assert!(structural.validate().is_ok());

        let mut mixed = structural;
        mixed
            .item_instruction_updates
            .push(ResourceIndexItemInstructionPatch {
                item_id: "item-1".to_owned(),
                indexing_note: "not published with structure".to_owned(),
            });
        assert!(mixed.validate().is_err());

        let duplicate = ResourceIndexReviewFactStructureAction::ExpandItemsOneLevel {
            item_ids: vec!["item-1".to_owned(), "item-1".to_owned()],
        };
        assert!(duplicate.validate().is_err());
        assert!(action.validate().is_ok());

        let discard = ResourceIndexReviewFactDecision {
            structure_action: Some(ResourceIndexReviewFactStructureAction::DiscardPendingUnit),
            field_overrides: Vec::new(),
            classification_overrides: Vec::new(),
            item_instruction_updates: Vec::new(),
            review_acknowledgements: None,
        };
        assert!(discard.validate().is_ok());
        assert_eq!(
            serde_json::to_value(
                discard
                    .structure_action
                    .as_ref()
                    .expect("discard structure action")
            )
            .expect("discard action should encode"),
            serde_json::json!({ "kind": "discard_pending_unit" })
        );

        let mut mixed_discard = discard;
        mixed_discard
            .item_instruction_updates
            .push(ResourceIndexItemInstructionPatch {
                item_id: "item-1".to_owned(),
                indexing_note: "must remain queue-only".to_owned(),
            });
        assert!(mixed_discard.validate().is_err());
    }

    #[test]
    fn boundary_decision_must_cover_every_review_entry_exactly_once() {
        let complete = ResourceIndexReviewBoundaryDecision {
            resolve_boundaries: vec![ResourceIndexBoundaryResolutionPatch {
                review_id: "review-1".to_owned(),
                boundary_relative_path: "artbooks".to_owned(),
                resolution: ResourceIndexBoundaryResolution::KeepAsItem,
            }],
            expand_directories: Vec::new(),
            reject_item_ids: Vec::new(),
            merge_containing_groups: Vec::new(),
        };
        assert!(complete.validate_against_entries(&[review_entry()]).is_ok());

        let missing = ResourceIndexReviewBoundaryDecision {
            resolve_boundaries: Vec::new(),
            expand_directories: Vec::new(),
            reject_item_ids: vec!["item-1".to_owned()],
            merge_containing_groups: Vec::new(),
        };
        assert!(missing.validate_against_entries(&[review_entry()]).is_err());
    }

    #[test]
    fn save_result_is_exactly_bound_to_submitted_units() {
        let request = ResourceIndexReviewSaveRequest {
            units: vec![binding(ResourceIndexReviewDecision::Fact(
                ResourceIndexReviewFactDecision {
                    structure_action: None,
                    field_overrides: Vec::new(),
                    classification_overrides: Vec::new(),
                    item_instruction_updates: Vec::new(),
                    review_acknowledgements: None,
                },
            ))],
            stage1_direct_decisions: Vec::new(),
        };
        let result = ResourceIndexReviewSaveResult {
            outcomes: vec![ResourceIndexReviewUnitSaveOutcome {
                entry_id: "entry-1".to_owned(),
                unit_id: "unit-1".to_owned(),
                payload_sha256: "a".repeat(64),
                status: ResourceIndexReviewUnitSaveStatus::Published,
                code: None,
            }],
            stage1_direct_outcomes: Vec::new(),
            remaining_unit_count: 0,
            review_complete: true,
        };
        assert!(result.validate_against(&request).is_ok());

        let mut stale = result;
        stale.outcomes[0].payload_sha256 = "b".repeat(64);
        assert!(stale.validate_against(&request).is_err());
    }

    #[test]
    fn discarded_outcome_is_successful_only_without_an_error_code() {
        let discarded = ResourceIndexReviewUnitSaveOutcome {
            entry_id: "entry-1".to_owned(),
            unit_id: "unit-1".to_owned(),
            payload_sha256: "a".repeat(64),
            status: ResourceIndexReviewUnitSaveStatus::Discarded,
            code: None,
        };
        discarded.validate().expect("successful discard outcome");
        assert_eq!(
            serde_json::to_value(&discarded).expect("discard outcome should encode")["status"],
            serde_json::json!("discarded")
        );

        let mut invalid = discarded;
        invalid.code = Some("resource.index_review_stale".to_owned());
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn decision_serialization_is_discriminated_and_strict() {
        let encoded = serde_json::to_value(binding(ResourceIndexReviewDecision::Fact(
            ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        )))
        .expect("decision should encode");
        assert_eq!(encoded["decision"]["kind"], "fact");

        let mut unknown = encoded;
        unknown["unexpected"] = serde_json::json!(true);
        assert!(serde_json::from_value::<ResourceIndexReviewUnitSaveDecision>(unknown).is_err());
    }

    #[test]
    fn draft_tombstone_is_distinct_from_final_override_removal() {
        let draft = ResourceIndexReviewFactDraft {
            entry_id: "entry-1".to_owned(),
            unit_id: "unit-1".to_owned(),
            base_automatic_payload_sha256: "a".repeat(64),
            item_ids: vec!["item-1".to_owned()],
            decision: ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: vec![ResourceIndexItemInstructionPatch {
                    item_id: "item-1".to_owned(),
                    indexing_note: String::new(),
                }],
                review_acknowledgements: None,
            },
            cleared_field_keys: vec![ResourceIndexFactKey {
                item_id: Some("item-1".to_owned()),
                field_id: "fact.title".to_owned(),
            }],
            cleared_classification_item_ids: vec!["item-1".to_owned()],
            review_acknowledgements: None,
            updated_at_unix_ms: 20,
        };
        draft.validate().expect("explicit clear draft");

        let mut empty = draft;
        empty.decision.item_instruction_updates.clear();
        empty.cleared_field_keys.clear();
        empty.cleared_classification_item_ids.clear();
        assert!(empty.validate().is_err());
    }
}
