use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES, RESOURCE_INDEX_DOCUMENT_SCHEMA_ID,
    RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION, RESOURCE_INDEX_REVIEW_MAX_REFILL_HISTORY,
    ResourceIndexBoundaryReviewEntry, ResourceIndexDocument, ResourceIndexDocumentProvenance,
    ResourceIndexFactProvenanceKind, ResourceIndexFactPublicationIntent,
    ResourceIndexFactReplacementFence, ResourceIndexFactReviewUnit,
    ResourceIndexFactReviewUnitStatus, ResourceIndexFactSnapshot, ResourceIndexFactsReceipt,
    ResourceIndexReviewBoundaryDraft, ResourceIndexReviewFactDraft,
    ResourceIndexReviewRefillAuditEntry, ResourceIndexReviewRefillTarget,
    ResourceIndexReviewSearchDiagnostics, ResourceIndexSourceSnapshot,
    ResourceIndexStageExecutionMode, ResourceIndexStageReceiptStatus, ResourceIndexStageReceipts,
    ResourceIndexStageState, ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
    ResourceManagerResourceItem,
};

use crate::fact_review_unit::{
    ResourceIndexFactReviewUnitScope, build_resource_index_fact_review_scopes,
    build_resource_index_fact_review_units, resource_index_fact_review_internal_group_key,
    resource_index_fact_review_unit_id, resource_index_fact_review_unit_sha256,
};
use crate::resource_boundary_index::ResourceBoundaryIndexProjection;

pub const RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_ID: &str = "yichen.resource_index.pending_review";
pub const RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_VERSION: u16 = 1;
const FACT_REVIEW_PUBLISH_PIPELINE_ID: &str = "resource.fact_review_queue.publish";
const FACT_REVIEW_PUBLISH_PRODUCER_ID: &str = "resource.fact_review_queue";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPendingReviewPayload {
    pub schema_id: String,
    pub schema_version: u16,
    pub body: ResourceIndexPendingReviewBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ResourceIndexPendingReviewBody {
    Fact(ResourceIndexPendingFactReviewPayload),
    Boundary(ResourceIndexPendingBoundaryReviewPayload),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPendingFactReviewPayload {
    #[serde(default)]
    pub publication_intent: ResourceIndexFactPublicationIntent,
    pub source_snapshot: ResourceIndexSourceSnapshot,
    pub package_script_facts: ResourceManagerPackageScriptFacts,
    pub package_semantics: ResourceManagerPackageLlmSemantics,
    pub review_unit: ResourceIndexFactReviewUnit,
    pub review_scope: ResourceIndexFactReviewUnitScope,
    pub items: Vec<ResourceManagerResourceItem>,
    pub fact_snapshot: ResourceIndexFactSnapshot,
    pub facts_receipt: ResourceIndexFactsReceipt,
    /// Immutable bounded search audit. Historical v1 rows omit it, preserving
    /// their exact canonical JSON and digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_diagnostics: Option<ResourceIndexReviewSearchDiagnostics>,
    /// Append-only automatic refill lineage. Empty histories are omitted so
    /// canonical digests for historical v1 queue rows remain byte-stable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refill_history: Vec<ResourceIndexReviewRefillAuditEntry>,
    /// Durable human edits for a unit that is not yet publishable. This never
    /// mutates the automatic fact snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_draft: Option<ResourceIndexReviewFactDraft>,
}

/// One queue payload plus the immutable-base snapshot after the reviewer has
/// supplied any human overrides. The pending payload remains intact so the
/// publication fence can still prove exactly which automatic result was
/// reviewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexAcceptedFactReviewPayload {
    pub pending_payload_sha256: String,
    pub fact: ResourceIndexPendingFactReviewPayload,
    /// Human-reviewed item projection. Only `indexing_note` may differ from the
    /// immutable pending payload; keeping it separate preserves the queue digest
    /// fence while allowing item-scoped guidance to publish atomically.
    pub reviewed_items: Vec<ResourceManagerResourceItem>,
    pub reviewed_fact_snapshot: ResourceIndexFactSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPendingBoundaryReviewPayload {
    pub source_snapshot: ResourceIndexSourceSnapshot,
    pub origin_run_id: String,
    pub projection: ResourceBoundaryIndexProjection,
    pub review_entries: Vec<ResourceIndexBoundaryReviewEntry>,
    pub boundary_fence_sha256: String,
    pub completed_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_draft: Option<ResourceIndexReviewBoundaryDraft>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIndexPendingReviewErrorKind {
    InvalidSchema,
    InvalidFactPayload,
    InvalidRefillTransition,
    InvalidAcceptedPayload,
    InvalidBoundaryPayload,
    InvalidPublishedDocument,
    SourceMismatch,
    MergeConflict,
    UnsupportedMergeState,
    Overflow,
    EncodingFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceIndexPendingReviewError {
    kind: ResourceIndexPendingReviewErrorKind,
}

impl ResourceIndexPendingReviewError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexPendingReviewErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceIndexPendingReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "resource pending review error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceIndexPendingReviewError {}

#[derive(Serialize)]
struct BoundaryFenceDigest<'a> {
    schema_id: &'static str,
    schema_version: u16,
    package_name: &'a str,
    credential_revision: u64,
    folder_modified_at_unix_ms: Option<u64>,
    total_size_bytes: Option<u64>,
    projection: &'a ResourceBoundaryIndexProjection,
    review_entries: &'a [ResourceIndexBoundaryReviewEntry],
}

#[derive(Serialize)]
struct BoundaryReviewIdentity<'a> {
    schema_id: &'static str,
    schema_version: u16,
    source_fingerprint_sha256: &'a str,
    boundary_relative_path: &'a str,
}

impl ResourceIndexPendingReviewPayload {
    #[must_use]
    pub fn fact(payload: ResourceIndexPendingFactReviewPayload) -> Self {
        Self {
            schema_id: RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_VERSION,
            body: ResourceIndexPendingReviewBody::Fact(payload),
        }
    }

    #[must_use]
    pub fn boundary(payload: ResourceIndexPendingBoundaryReviewPayload) -> Self {
        Self {
            schema_id: RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_VERSION,
            body: ResourceIndexPendingReviewBody::Boundary(payload),
        }
    }

    pub fn validate(&self) -> Result<(), ResourceIndexPendingReviewError> {
        if self.schema_id != RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_PENDING_REVIEW_SCHEMA_VERSION
        {
            return Err(error(ResourceIndexPendingReviewErrorKind::InvalidSchema));
        }
        match &self.body {
            ResourceIndexPendingReviewBody::Fact(payload) => payload.validate(),
            ResourceIndexPendingReviewBody::Boundary(payload) => payload.validate(),
        }
    }

    pub fn canonical_sha256(&self) -> Result<String, ResourceIndexPendingReviewError> {
        self.validate()?;
        let encoded = serde_json::to_vec(self)
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::EncodingFailed))?;
        Ok(sha256_hex(&encoded))
    }

    pub fn idempotently_matches(
        &self,
        other: &Self,
    ) -> Result<bool, ResourceIndexPendingReviewError> {
        Ok(self.canonical_sha256()? == other.canonical_sha256()?)
    }

    #[must_use]
    pub const fn as_fact(&self) -> Option<&ResourceIndexPendingFactReviewPayload> {
        match &self.body {
            ResourceIndexPendingReviewBody::Fact(payload) => Some(payload),
            ResourceIndexPendingReviewBody::Boundary(_) => None,
        }
    }
}

/// Canonical digest of only the automatic Pending Fact base. Human draft edits
/// are removed before hashing, while refill history remains part of the base.
pub fn resource_index_pending_fact_automatic_sha256(
    payload: &ResourceIndexPendingReviewPayload,
) -> Result<String, ResourceIndexPendingReviewError> {
    let fact = payload
        .as_fact()
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    pending_fact_automatic_sha256(fact)
}

pub fn resource_index_pending_boundary_automatic_sha256(
    payload: &ResourceIndexPendingReviewPayload,
) -> Result<String, ResourceIndexPendingReviewError> {
    let ResourceIndexPendingReviewBody::Boundary(boundary) = &payload.body else {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload,
        ));
    };
    let mut automatic = boundary.clone();
    automatic.review_draft = None;
    ResourceIndexPendingReviewPayload::boundary(automatic).canonical_sha256()
}

pub fn resource_index_pending_review_automatic_sha256(
    payload: &ResourceIndexPendingReviewPayload,
) -> Result<String, ResourceIndexPendingReviewError> {
    match &payload.body {
        ResourceIndexPendingReviewBody::Fact(_) => {
            resource_index_pending_fact_automatic_sha256(payload)
        }
        ResourceIndexPendingReviewBody::Boundary(_) => {
            resource_index_pending_boundary_automatic_sha256(payload)
        }
    }
}

/// Attaches the immutable search audit before a Fact payload enters review.
/// Diagnostics cannot be replaced or introduced underneath a human draft.
pub fn attach_resource_index_pending_fact_search_diagnostics(
    mut payload: ResourceIndexPendingReviewPayload,
    diagnostics: ResourceIndexReviewSearchDiagnostics,
) -> Result<ResourceIndexPendingReviewPayload, ResourceIndexPendingReviewError> {
    payload.validate()?;
    let ResourceIndexPendingReviewBody::Fact(fact) = &mut payload.body else {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    };
    if fact.search_diagnostics.is_some() || fact.review_draft.is_some() {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    diagnostics
        .validate_against(&fact.review_unit, &fact.fact_snapshot)
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    fact.search_diagnostics = Some(diagnostics);
    payload.validate()?;
    Ok(payload)
}

fn pending_fact_automatic_sha256(
    fact: &ResourceIndexPendingFactReviewPayload,
) -> Result<String, ResourceIndexPendingReviewError> {
    let mut automatic = fact.clone();
    automatic.review_draft = None;
    ResourceIndexPendingReviewPayload::fact(automatic).canonical_sha256()
}

impl ResourceIndexPendingFactReviewPayload {
    pub fn validate(&self) -> Result<(), ResourceIndexPendingReviewError> {
        self.source_snapshot
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        self.publication_intent
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        self.package_script_facts
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        self.package_semantics
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        self.review_unit
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        self.fact_snapshot
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        self.facts_receipt
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        if let Some(diagnostics) = &self.search_diagnostics {
            diagnostics
                .validate_against(&self.review_unit, &self.fact_snapshot)
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        }

        if self.review_unit.status != ResourceIndexFactReviewUnitStatus::Pending
            || self.review_unit.reviewed_at_unix_ms.is_some()
            || !self.fact_snapshot.requires_review
            || self.items.is_empty()
            || self
                .items
                .windows(2)
                .any(|pair| pair[0].item_id >= pair[1].item_id)
            || self.items.iter().map(|item| item.item_id.as_str()).ne(self
                .review_unit
                .item_ids
                .iter()
                .map(String::as_str))
            || self
                .fact_snapshot
                .item_ids
                .iter()
                .map(String::as_str)
                .ne(self.review_unit.item_ids.iter().map(String::as_str))
            || self.review_scope.item_ids != self.review_unit.item_ids
            || self.review_scope.containing_group != self.review_unit.containing_group
            || self.review_scope.internal_group_key != self.review_unit.internal_group_key
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
        if let ResourceIndexFactPublicationIntent::ReplaceExisting(fence) = &self.publication_intent
            && (fence.target.internal_group_key != self.review_unit.internal_group_key
                || fence.target.item_ids != self.review_unit.item_ids)
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
        for item in &self.items {
            item.validate()
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        }
        validate_unit_containment(&self.items, &self.review_unit, &self.review_scope)?;
        validate_refill_history(self)?;
        validate_review_draft(self)?;

        if self.source_snapshot.credential_revision != self.fact_snapshot.credential_revision
            || self.source_snapshot.folder_modified_at_unix_ms
                != self.package_script_facts.folder_modified_at_unix_ms
            || self.source_snapshot.total_size_bytes != self.package_script_facts.total_size_bytes
            || self.review_unit.source_fingerprint_sha256
                != self.fact_snapshot.source_fingerprint_sha256
            || self.review_unit.fact_generation != self.fact_snapshot.generation
            || self.review_unit.unit_id
                != resource_index_fact_review_unit_id(
                    &self.review_unit.origin_run_id,
                    &self.fact_snapshot.source_fingerprint_sha256,
                    &self.fact_snapshot.item_ids,
                )
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?
            || self.review_unit.unit_fact_sha256
                != resource_index_fact_review_unit_sha256(
                    &self.fact_snapshot,
                    &self.fact_snapshot.item_ids,
                )
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
        if !self.fact_snapshot.human_overrides.is_empty()
            || self
                .fact_snapshot
                .classifications
                .iter()
                .any(|classification| classification.human_override.is_some())
            || !fact_runs_match(
                &self.fact_snapshot,
                self.review_unit.origin_run_id.as_str(),
                &self.refill_history,
            )
            || !item_runs_match(&self.items, self.review_unit.origin_run_id.as_str())
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }

        let snapshot_sha256 = self
            .fact_snapshot
            .canonical_sha256()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        if self.facts_receipt.status != ResourceIndexStageReceiptStatus::Completed
            || self.facts_receipt.receipt_id != pending_fact_receipt_id(&self.review_unit.unit_id)
            || self.facts_receipt.run_id != self.review_unit.origin_run_id
            || self.facts_receipt.fact_snapshot_revision != self.fact_snapshot.revision
            || self.facts_receipt.fact_snapshot_sha256 != snapshot_sha256
            || self.facts_receipt.completed_at_unix_ms != self.review_unit.completed_at_unix_ms
            || !self.fact_snapshot.is_terminal()
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
        if self
            .package_semantics
            .provenance
            .as_ref()
            .is_some_and(|provenance| {
                provenance.run_id != self.review_unit.origin_run_id
                    || provenance.generated_at_unix_ms > self.review_unit.completed_at_unix_ms
            })
            || self.source_snapshot.captured_at_unix_ms > self.review_unit.completed_at_unix_ms
            || self.fact_snapshot.captured_at_unix_ms > self.review_unit.completed_at_unix_ms
            || self.package_script_facts.observed_at_unix_ms > self.review_unit.completed_at_unix_ms
            || self.items.iter().any(|item| {
                item.script_facts.inspected_at_unix_ms > self.review_unit.completed_at_unix_ms
                    || item
                        .llm_semantics
                        .provenance
                        .as_ref()
                        .is_some_and(|provenance| {
                            provenance.generated_at_unix_ms > self.review_unit.completed_at_unix_ms
                        })
            })
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
        Ok(())
    }
}

/// Validates one append-only automatic refill over an existing Pending Fact
/// unit. The logical review identity remains stable; only the automatic Fact
/// generation and its receipt may advance.
pub fn validate_resource_index_pending_fact_refill_transition(
    current: &ResourceIndexPendingReviewPayload,
    replacement: &ResourceIndexPendingReviewPayload,
) -> Result<(), ResourceIndexPendingReviewError> {
    current
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition))?;
    replacement
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition))?;
    let (Some(current), Some(replacement)) = (current.as_fact(), replacement.as_fact()) else {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    };
    let Some(audit) = replacement.refill_history.last() else {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    };
    if replacement.refill_history.len() != current.refill_history.len() + 1
        || replacement.refill_history[..current.refill_history.len()] != current.refill_history
        || audit.input_payload_sha256
            != ResourceIndexPendingReviewPayload::fact(current.clone()).canonical_sha256()?
        || current.publication_intent != replacement.publication_intent
        || current.source_snapshot != replacement.source_snapshot
        || current.package_script_facts != replacement.package_script_facts
        || current.package_semantics != replacement.package_semantics
        || current.review_scope != replacement.review_scope
        || current.items != replacement.items
        || current.search_diagnostics != replacement.search_diagnostics
        || current.review_unit.unit_id != replacement.review_unit.unit_id
        || current.review_unit.item_ids != replacement.review_unit.item_ids
        || current.review_unit.containing_group != replacement.review_unit.containing_group
        || current.review_unit.internal_group_key != replacement.review_unit.internal_group_key
        || current.review_unit.source_fingerprint_sha256
            != replacement.review_unit.source_fingerprint_sha256
        || current.review_unit.origin_run_id != replacement.review_unit.origin_run_id
        || current.review_unit.status != replacement.review_unit.status
        || current.review_unit.reviewed_at_unix_ms != replacement.review_unit.reviewed_at_unix_ms
        || audit.completed_at_unix_ms < current.review_unit.completed_at_unix_ms
        || replacement.review_unit.completed_at_unix_ms != audit.completed_at_unix_ms
        || current.fact_snapshot.schema_id != replacement.fact_snapshot.schema_id
        || current.fact_snapshot.schema_version != replacement.fact_snapshot.schema_version
        || current.fact_snapshot.credential_revision
            != replacement.fact_snapshot.credential_revision
        || current.fact_snapshot.source_fingerprint_sha256
            != replacement.fact_snapshot.source_fingerprint_sha256
        || current.fact_snapshot.item_ids != replacement.fact_snapshot.item_ids
        || current.fact_snapshot.required_facts != replacement.fact_snapshot.required_facts
        || current.fact_snapshot.script_values != replacement.fact_snapshot.script_values
        || current.fact_snapshot.human_overrides != replacement.fact_snapshot.human_overrides
        || current.fact_snapshot.requires_review != replacement.fact_snapshot.requires_review
        || replacement.fact_snapshot.revision
            != current
                .fact_snapshot
                .revision
                .checked_add(1)
                .ok_or_else(|| {
                    error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition)
                })?
        || replacement.fact_snapshot.generation
            != current
                .fact_snapshot
                .generation
                .checked_add(1)
                .ok_or_else(|| {
                    error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition)
                })?
        || replacement.fact_snapshot.captured_at_unix_ms != audit.completed_at_unix_ms
        || replacement.review_unit.fact_generation != replacement.fact_snapshot.generation
        || current.facts_receipt.receipt_id != replacement.facts_receipt.receipt_id
        || current.facts_receipt.run_id != replacement.facts_receipt.run_id
        || current.facts_receipt.status != replacement.facts_receipt.status
        || replacement.facts_receipt.fact_snapshot_revision != replacement.fact_snapshot.revision
        || replacement.facts_receipt.completed_at_unix_ms != audit.completed_at_unix_ms
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    }
    validate_refill_draft_transition(current, replacement, audit)?;

    let mut observed_targets = BTreeSet::new();
    if current.fact_snapshot.generated_values.len()
        != replacement.fact_snapshot.generated_values.len()
        || current.fact_snapshot.classifications.len()
            != replacement.fact_snapshot.classifications.len()
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    }
    for (before, after) in current
        .fact_snapshot
        .generated_values
        .iter()
        .zip(&replacement.fact_snapshot.generated_values)
    {
        let target = ResourceIndexReviewRefillTarget::Field {
            item_id: before.item_id.clone(),
            field_id: before.value.field_id.clone(),
        };
        if before.item_id != after.item_id || before.value.field_id != after.value.field_id {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
            ));
        }
        if audit.targets.binary_search(&target).is_ok() {
            if before.value.status.passes_review()
                && !review_draft_clears_target(current.review_draft.as_ref(), &target)
                || !refill_target_result_matches(
                    &after.provenance,
                    &audit.refill_run_id,
                    current.review_unit.completed_at_unix_ms,
                    audit.completed_at_unix_ms,
                )
            {
                return Err(error(
                    ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
                ));
            }
            observed_targets.insert(target);
        } else if before != after {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
            ));
        }
    }
    for (before, after) in current
        .fact_snapshot
        .classifications
        .iter()
        .zip(&replacement.fact_snapshot.classifications)
    {
        let target = ResourceIndexReviewRefillTarget::Classification {
            item_id: before.item_id.clone(),
        };
        if before.item_id != after.item_id {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
            ));
        }
        if audit.targets.binary_search(&target).is_ok() {
            if before.is_resolved()
                && !review_draft_clears_target(current.review_draft.as_ref(), &target)
                || after.human_override.is_some()
                || !refill_target_result_matches(
                    &after.generated.provenance,
                    &audit.refill_run_id,
                    current.review_unit.completed_at_unix_ms,
                    audit.completed_at_unix_ms,
                )
            {
                return Err(error(
                    ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
                ));
            }
            observed_targets.insert(target);
        } else if before != after {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
            ));
        }
    }
    if observed_targets.len() != audit.targets.len()
        || observed_targets.iter().ne(audit.targets.iter())
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    }
    Ok(())
}

/// Projects the only draft state a refill may carry into its replacement
/// payload. Non-empty human values are never model targets. Cleared tombstones
/// remain until the corresponding refill result becomes review-complete.
pub fn project_resource_index_pending_fact_refill_draft(
    current: &ResourceIndexPendingReviewPayload,
    replacement: &ResourceIndexPendingReviewPayload,
) -> Result<Option<ResourceIndexReviewFactDraft>, ResourceIndexPendingReviewError> {
    current
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition))?;
    let (Some(current_fact), Some(replacement_fact)) = (current.as_fact(), replacement.as_fact())
    else {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    };
    let Some(audit) = replacement_fact.refill_history.last() else {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    };
    if replacement_fact.refill_history.len() != current_fact.refill_history.len() + 1
        || replacement_fact.refill_history[..current_fact.refill_history.len()]
            != current_fact.refill_history
        || audit.input_payload_sha256 != current.canonical_sha256()?
        || audit.unit_id != current_fact.review_unit.unit_id
        || audit.origin_run_id != current_fact.review_unit.origin_run_id
        || audit.source_fingerprint_sha256 != current_fact.review_unit.source_fingerprint_sha256
        || audit.item_ids != current_fact.review_unit.item_ids
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    }
    project_refill_draft(current_fact, replacement_fact, audit)
}

fn validate_refill_draft_transition(
    current: &ResourceIndexPendingFactReviewPayload,
    replacement: &ResourceIndexPendingFactReviewPayload,
    audit: &ResourceIndexReviewRefillAuditEntry,
) -> Result<(), ResourceIndexPendingReviewError> {
    let expected = project_refill_draft(current, replacement, audit)?;
    if replacement.review_draft == expected {
        Ok(())
    } else {
        Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ))
    }
}

fn project_refill_draft(
    current: &ResourceIndexPendingFactReviewPayload,
    replacement: &ResourceIndexPendingFactReviewPayload,
    audit: &ResourceIndexReviewRefillAuditEntry,
) -> Result<Option<ResourceIndexReviewFactDraft>, ResourceIndexPendingReviewError> {
    let Some(current_draft) = &current.review_draft else {
        return Ok(None);
    };
    if current_draft.decision.field_overrides.iter().any(|patch| {
        audit
            .targets
            .binary_search(&ResourceIndexReviewRefillTarget::Field {
                item_id: patch.item_id.clone(),
                field_id: patch.field_id.clone(),
            })
            .is_ok()
    }) || current_draft
        .decision
        .classification_overrides
        .iter()
        .any(|patch| {
            audit
                .targets
                .binary_search(&ResourceIndexReviewRefillTarget::Classification {
                    item_id: patch.item_id.clone(),
                })
                .is_ok()
        })
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidRefillTransition,
        ));
    }

    let mut expected = current_draft.clone();
    expected.base_automatic_payload_sha256 = pending_fact_automatic_sha256(replacement)?;
    expected.cleared_field_keys.retain(|key| {
        let target = ResourceIndexReviewRefillTarget::Field {
            item_id: key.item_id.clone(),
            field_id: key.field_id.clone(),
        };
        if audit.targets.binary_search(&target).is_err() {
            return true;
        }
        !replacement
            .fact_snapshot
            .generated_values
            .iter()
            .any(|value| {
                value.item_id == key.item_id
                    && value.value.field_id == key.field_id
                    && value.value.status.passes_review()
            })
    });
    expected.cleared_classification_item_ids.retain(|item_id| {
        let target = ResourceIndexReviewRefillTarget::Classification {
            item_id: item_id.clone(),
        };
        if audit.targets.binary_search(&target).is_err() {
            return true;
        }
        !replacement
            .fact_snapshot
            .classifications
            .iter()
            .any(|value| value.item_id == *item_id && value.is_resolved())
    });
    Ok(review_draft_has_content(&expected).then_some(expected))
}

fn review_draft_has_content(draft: &ResourceIndexReviewFactDraft) -> bool {
    !draft.decision.field_overrides.is_empty()
        || !draft.decision.classification_overrides.is_empty()
        || !draft.decision.item_instruction_updates.is_empty()
        || !draft.cleared_field_keys.is_empty()
        || !draft.cleared_classification_item_ids.is_empty()
        || draft.review_acknowledgements.is_some()
}

fn review_draft_clears_target(
    draft: Option<&ResourceIndexReviewFactDraft>,
    target: &ResourceIndexReviewRefillTarget,
) -> bool {
    draft.is_some_and(|draft| match target {
        ResourceIndexReviewRefillTarget::Field { item_id, field_id } => draft
            .cleared_field_keys
            .binary_search(&yichen_contracts::ResourceIndexFactKey {
                item_id: item_id.clone(),
                field_id: field_id.clone(),
            })
            .is_ok(),
        ResourceIndexReviewRefillTarget::Classification { item_id } => draft
            .cleared_classification_item_ids
            .binary_search(item_id)
            .is_ok(),
    })
}

fn refill_target_result_matches(
    provenance: &yichen_contracts::ResourceIndexFactProvenance,
    refill_run_id: &str,
    not_before_unix_ms: u64,
    completed_at_unix_ms: u64,
) -> bool {
    provenance.recorded_at_unix_ms >= not_before_unix_ms
        && provenance.recorded_at_unix_ms <= completed_at_unix_ms
        && (provenance.kind == ResourceIndexFactProvenanceKind::ReviewPending
            && provenance.run_id.is_none()
            || provenance.kind == ResourceIndexFactProvenanceKind::ModelGenerated
                && provenance.run_id.as_deref() == Some(refill_run_id))
}

impl ResourceIndexAcceptedFactReviewPayload {
    pub fn validate(&self) -> Result<(), ResourceIndexPendingReviewError> {
        let pending = ResourceIndexPendingReviewPayload::fact(self.fact.clone());
        pending
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?;
        if self.pending_payload_sha256
            != pending
                .canonical_sha256()
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload,
            ));
        }
        self.reviewed_fact_snapshot
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?;
        if !reviewed_items_preserve_automatic_base(&self.fact.items, &self.reviewed_items)
            || !reviewed_snapshot_preserves_automatic_base(
                &self.fact.fact_snapshot,
                &self.reviewed_fact_snapshot,
            )
            || !reviewed_snapshot_resolves_draft_tombstones(
                self.fact.review_draft.as_ref(),
                &self.reviewed_fact_snapshot,
            )
            || self.reviewed_fact_snapshot.requires_review
            || !self.reviewed_fact_snapshot.is_review_complete()
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload,
            ));
        }
        Ok(())
    }
}

impl ResourceIndexPendingBoundaryReviewPayload {
    pub fn validate(&self) -> Result<(), ResourceIndexPendingReviewError> {
        self.source_snapshot
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
        self.projection
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
        let expected_entries = boundary_review_entries_for_projection(&self.projection)?;
        if !valid_identifier(&self.origin_run_id)
            || self.projection.package_name != self.source_snapshot.package_name
            || !self.projection.requires_review
            || self.review_entries.is_empty()
            || self.review_entries.len() > RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES
            || self
                .review_entries
                .windows(2)
                .any(|pair| pair[0].review_id >= pair[1].review_id)
            || self.review_entries != expected_entries
            || self.completed_at_unix_ms < self.source_snapshot.captured_at_unix_ms
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload,
            ));
        }
        for entry in &self.review_entries {
            entry
                .validate()
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
        }
        if let Some(draft) = &self.review_draft {
            draft
                .validate()
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
            let pending = ResourceIndexPendingReviewPayload::boundary(self.clone());
            if draft.base_automatic_payload_sha256
                != resource_index_pending_boundary_automatic_sha256(&pending)?
                || draft.updated_at_unix_ms < self.completed_at_unix_ms
                || draft.decision.resolve_boundaries.iter().any(|patch| {
                    !self.review_entries.iter().any(|entry| {
                        entry.review_id == patch.review_id
                            && entry.boundary_relative_path == patch.boundary_relative_path
                    })
                })
                || draft.decision.expand_directories.iter().any(|patch| {
                    let Some(review_id) = patch.review_id.as_deref() else {
                        return true;
                    };
                    !self.review_entries.iter().any(|entry| {
                        entry.review_id == review_id
                            && entry.boundary_relative_path == patch.boundary_relative_path
                    })
                })
            {
                return Err(error(
                    ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload,
                ));
            }
        }
        let expected =
            resource_index_boundary_review_fence_sha256(&self.source_snapshot, &self.projection)?;
        if self.boundary_fence_sha256 != expected {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload,
            ));
        }
        Ok(())
    }
}

pub fn build_pending_fact_review_payload(
    source_snapshot: &ResourceIndexSourceSnapshot,
    package_script_facts: &ResourceManagerPackageScriptFacts,
    package_semantics: &ResourceManagerPackageLlmSemantics,
    all_items: &[ResourceManagerResourceItem],
    full_snapshot: &ResourceIndexFactSnapshot,
    review_scopes: &[ResourceIndexFactReviewUnitScope],
    review_unit: &ResourceIndexFactReviewUnit,
) -> Result<ResourceIndexPendingReviewPayload, ResourceIndexPendingReviewError> {
    let owns_package_facts = review_scopes
        .first()
        .is_some_and(|scope| scope.internal_group_key == review_unit.internal_group_key);
    build_pending_fact_review_payload_with_intent(
        source_snapshot,
        package_script_facts,
        package_semantics,
        all_items,
        full_snapshot,
        review_scopes,
        review_unit,
        owns_package_facts,
        ResourceIndexFactPublicationIntent::Append,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_pending_fact_review_payload_with_intent(
    source_snapshot: &ResourceIndexSourceSnapshot,
    package_script_facts: &ResourceManagerPackageScriptFacts,
    package_semantics: &ResourceManagerPackageLlmSemantics,
    all_items: &[ResourceManagerResourceItem],
    full_snapshot: &ResourceIndexFactSnapshot,
    review_scopes: &[ResourceIndexFactReviewUnitScope],
    review_unit: &ResourceIndexFactReviewUnit,
    owns_package_facts: bool,
    publication_intent: ResourceIndexFactPublicationIntent,
) -> Result<ResourceIndexPendingReviewPayload, ResourceIndexPendingReviewError> {
    source_snapshot
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    full_snapshot
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    validate_full_item_projection(all_items, full_snapshot)?;
    validate_review_unit_against_full_projection(
        all_items,
        full_snapshot,
        review_scopes,
        review_unit,
    )?;

    let items = select_items(all_items, &review_unit.item_ids)?;
    let review_scope = review_scopes
        .iter()
        .find(|scope| scope.internal_group_key == review_unit.internal_group_key)
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?
        .clone();
    let fact_snapshot =
        subset_fact_snapshot(full_snapshot, &review_unit.item_ids, owns_package_facts)?;
    let facts_receipt = ResourceIndexFactsReceipt {
        receipt_id: pending_fact_receipt_id(&review_unit.unit_id),
        run_id: review_unit.origin_run_id.clone(),
        status: ResourceIndexStageReceiptStatus::Completed,
        fact_snapshot_revision: fact_snapshot.revision,
        fact_snapshot_sha256: fact_snapshot
            .canonical_sha256()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?,
        completed_at_unix_ms: review_unit.completed_at_unix_ms,
    };
    let payload = ResourceIndexPendingReviewPayload::fact(ResourceIndexPendingFactReviewPayload {
        publication_intent,
        source_snapshot: source_snapshot.clone(),
        package_script_facts: package_script_facts.clone(),
        package_semantics: package_semantics.clone(),
        review_unit: review_unit.clone(),
        review_scope,
        items,
        fact_snapshot,
        facts_receipt,
        search_diagnostics: None,
        refill_history: Vec::new(),
        review_draft: None,
    });
    payload.validate()?;
    Ok(payload)
}

pub fn build_accepted_fact_review_payload(
    pending: &ResourceIndexPendingReviewPayload,
    reviewed_fact_snapshot: ResourceIndexFactSnapshot,
) -> Result<ResourceIndexAcceptedFactReviewPayload, ResourceIndexPendingReviewError> {
    let reviewed_items = pending
        .as_fact()
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?
        .items
        .clone();
    build_accepted_fact_review_payload_with_items(pending, reviewed_items, reviewed_fact_snapshot)
}

pub fn build_accepted_fact_review_payload_with_items(
    pending: &ResourceIndexPendingReviewPayload,
    reviewed_items: Vec<ResourceManagerResourceItem>,
    mut reviewed_fact_snapshot: ResourceIndexFactSnapshot,
) -> Result<ResourceIndexAcceptedFactReviewPayload, ResourceIndexPendingReviewError> {
    pending.validate()?;
    let fact = pending
        .as_fact()
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?
        .clone();
    reviewed_fact_snapshot.requires_review = false;
    let accepted = ResourceIndexAcceptedFactReviewPayload {
        pending_payload_sha256: pending.canonical_sha256()?,
        fact,
        reviewed_items,
        reviewed_fact_snapshot,
    };
    accepted.validate()?;
    Ok(accepted)
}

pub fn build_pending_boundary_review_payload(
    source_snapshot: &ResourceIndexSourceSnapshot,
    origin_run_id: &str,
    projection: ResourceBoundaryIndexProjection,
    completed_at_unix_ms: u64,
) -> Result<ResourceIndexPendingReviewPayload, ResourceIndexPendingReviewError> {
    let review_entries = boundary_review_entries_for_projection(&projection)?;
    let boundary_fence_sha256 =
        resource_index_boundary_review_fence_sha256(source_snapshot, &projection)?;
    let payload =
        ResourceIndexPendingReviewPayload::boundary(ResourceIndexPendingBoundaryReviewPayload {
            source_snapshot: source_snapshot.clone(),
            origin_run_id: origin_run_id.to_owned(),
            projection,
            review_entries,
            boundary_fence_sha256,
            completed_at_unix_ms,
            review_draft: None,
        });
    payload.validate()?;
    Ok(payload)
}

pub fn resource_index_boundary_review_fence_sha256(
    source_snapshot: &ResourceIndexSourceSnapshot,
    projection: &ResourceBoundaryIndexProjection,
) -> Result<String, ResourceIndexPendingReviewError> {
    source_snapshot
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
    projection
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
    let review_entries = boundary_review_entries_for_projection(projection)?;
    if projection.package_name != source_snapshot.package_name
        || !projection.requires_review
        || review_entries.is_empty()
        || review_entries.len() > RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES
        || review_entries
            .windows(2)
            .any(|pair| pair[0].review_id >= pair[1].review_id)
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload,
        ));
    }
    for entry in &review_entries {
        entry
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
    }
    let fence = BoundaryFenceDigest {
        schema_id: "yichen.resource_index.pending_boundary_review.fence",
        schema_version: 1,
        package_name: &source_snapshot.package_name,
        credential_revision: source_snapshot.credential_revision,
        folder_modified_at_unix_ms: source_snapshot.folder_modified_at_unix_ms,
        total_size_bytes: source_snapshot.total_size_bytes,
        projection,
        review_entries: &review_entries,
    };
    let encoded = serde_json::to_vec(&fence)
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::EncodingFailed))?;
    Ok(sha256_hex(&encoded))
}

fn boundary_review_entries_for_projection(
    projection: &ResourceBoundaryIndexProjection,
) -> Result<Vec<ResourceIndexBoundaryReviewEntry>, ResourceIndexPendingReviewError> {
    projection
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
    let mut entries = projection
        .review
        .iter()
        .map(|review| {
            let identity = BoundaryReviewIdentity {
                schema_id: "yichen.resource_index.pending_boundary_review.entry",
                schema_version: 1,
                source_fingerprint_sha256: &projection.source_fingerprint_sha256,
                boundary_relative_path: &review.boundary_relative_path,
            };
            let encoded = serde_json::to_vec(&identity)
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::EncodingFailed))?;
            let digest = sha256_hex(&encoded);
            let source_label = if review.boundary_relative_path == "." {
                projection.package_name.clone()
            } else {
                review
                    .boundary_relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&review.boundary_relative_path)
                    .to_owned()
            };
            let containing_group =
                review
                    .boundary_relative_path
                    .rsplit_once('/')
                    .and_then(|(parent, _)| {
                        (parent != ".")
                            .then(|| parent.rsplit('/').next().unwrap_or(parent).to_owned())
                    });
            Ok(ResourceIndexBoundaryReviewEntry {
                review_id: format!("boundary-review-{}", &digest[..32]),
                boundary_relative_path: review.boundary_relative_path.clone(),
                containing_group,
                source_label: Some(source_label),
                reason: review.reason.clone(),
            })
        })
        .collect::<Result<Vec<_>, ResourceIndexPendingReviewError>>()?;
    entries.sort_by(|left, right| left.review_id.cmp(&right.review_id));
    if entries.is_empty()
        || entries.len() > RESOURCE_INDEX_BOUNDARY_MAX_REVIEW_ENTRIES
        || entries
            .windows(2)
            .any(|pair| pair[0].review_id >= pair[1].review_id)
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload,
        ));
    }
    for entry in &entries {
        entry
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload))?;
    }
    Ok(entries)
}

struct ReviewedFactAddition<'a> {
    accepted: &'a ResourceIndexAcceptedFactReviewPayload,
    unit: ResourceIndexFactReviewUnit,
}

/// Publishes only review units that the human review gate has accepted. No YCR
/// exists for automatic Pending output: the first accepted unit creates the
/// document, and later accepted units append to that reviewed-only document.
pub fn publish_reviewed_fact_payloads(
    published: Option<&ResourceIndexDocument>,
    accepted_payloads: &[ResourceIndexAcceptedFactReviewPayload],
    publish_run_id: &str,
    published_at_unix_ms: u64,
) -> Result<ResourceIndexDocument, ResourceIndexPendingReviewError> {
    if accepted_payloads.is_empty()
        || !valid_identifier(publish_run_id)
        || published_at_unix_ms == 0
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
        ));
    }
    let replacement_count = accepted_payloads
        .iter()
        .filter(|accepted| {
            matches!(
                accepted.fact.publication_intent,
                ResourceIndexFactPublicationIntent::ReplaceExisting(_)
            )
        })
        .count();
    if replacement_count > 0 {
        if replacement_count != accepted_payloads.len() {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
            ));
        }
        return publish_reindexed_fact_payloads(
            published
                .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?,
            accepted_payloads,
            publish_run_id,
            published_at_unix_ms,
        );
    }
    if let Some(published) = published {
        validate_published_review_document(published)?;
        if published_at_unix_ms < published.provenance.committed_at_unix_ms {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
            ));
        }
    }

    let existing_units = published
        .into_iter()
        .flat_map(|document| document.index_stage.review_units.iter())
        .map(|unit| (unit.unit_id.clone(), unit))
        .collect::<BTreeMap<_, _>>();
    let existing_items = published
        .into_iter()
        .flat_map(|document| document.items.iter())
        .map(|item| (item.item_id.clone(), item))
        .collect::<BTreeMap<_, _>>();
    let existing_orphans = published
        .into_iter()
        .flat_map(|document| document.orphaned_artifacts.iter())
        .filter_map(|orphan| orphan.reference.item_id.clone())
        .collect::<BTreeSet<_>>();
    let mut internal_group_keys = BTreeMap::new();
    for unit in existing_units.values() {
        if internal_group_keys
            .insert(unit.internal_group_key.clone(), unit.unit_id.clone())
            .is_some()
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
            ));
        }
    }

    let seed = &accepted_payloads[0].fact;
    let published_snapshot =
        published.and_then(|document| document.index_stage.fact_snapshot.as_ref());
    let mut queued_units = BTreeMap::new();
    let mut queued_item_ids = BTreeSet::new();
    let mut additions = Vec::new();

    for accepted in accepted_payloads {
        accepted.validate()?;
        validate_publish_time(accepted, published_at_unix_ms)?;
        match (published, published_snapshot) {
            (Some(document), Some(snapshot)) => {
                validate_merge_compatibility(document, snapshot, &accepted.fact)?;
            }
            (None, None) => validate_fact_context_compatibility(seed, &accepted.fact)?,
            _ => {
                return Err(error(
                    ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
                ));
            }
        }

        let unit_fact_sha256 = resource_index_fact_review_unit_sha256(
            &accepted.reviewed_fact_snapshot,
            &accepted.fact.review_unit.item_ids,
        )
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?;
        let mut reviewed_unit = accepted.fact.review_unit.clone();
        reviewed_unit.unit_fact_sha256 = unit_fact_sha256;
        reviewed_unit.status = ResourceIndexFactReviewUnitStatus::Reviewed;
        reviewed_unit.reviewed_at_unix_ms = Some(published_at_unix_ms);
        reviewed_unit
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?;

        if let Some(existing_unit) = existing_units.get(&reviewed_unit.unit_id) {
            let existing_unit_items = reviewed_unit
                .item_ids
                .iter()
                .map(|item_id| {
                    existing_items
                        .get(item_id)
                        .copied()
                        .cloned()
                        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::MergeConflict))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if existing_unit.unit_fact_sha256 == reviewed_unit.unit_fact_sha256
                && existing_unit.item_ids == reviewed_unit.item_ids
                && existing_unit.containing_group == reviewed_unit.containing_group
                && existing_unit.internal_group_key == reviewed_unit.internal_group_key
                && existing_unit.source_fingerprint_sha256
                    == reviewed_unit.source_fingerprint_sha256
                && existing_unit.fact_generation == reviewed_unit.fact_generation
                && existing_unit_items == accepted.reviewed_items
            {
                continue;
            } else {
                return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
            }
        }
        if let Some(existing_index) = queued_units.get(&reviewed_unit.unit_id).copied() {
            let existing_addition: &ReviewedFactAddition<'_> = &additions[existing_index];
            if existing_addition.unit.unit_fact_sha256 == reviewed_unit.unit_fact_sha256
                && existing_addition.unit.containing_group == reviewed_unit.containing_group
                && existing_addition.unit.internal_group_key == reviewed_unit.internal_group_key
                && existing_addition.accepted.reviewed_items == accepted.reviewed_items
            {
                continue;
            } else {
                return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
            }
        }
        if reviewed_unit.item_ids.iter().any(|item_id| {
            existing_items.contains_key(item_id) || !queued_item_ids.insert(item_id.clone())
        }) || reviewed_unit
            .item_ids
            .iter()
            .any(|item_id| existing_orphans.contains(item_id))
        {
            return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
        }
        if internal_group_keys
            .insert(
                reviewed_unit.internal_group_key.clone(),
                reviewed_unit.unit_id.clone(),
            )
            .is_some()
        {
            return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
        }
        queued_units.insert(reviewed_unit.unit_id.clone(), additions.len());
        additions.push(ReviewedFactAddition {
            accepted,
            unit: reviewed_unit,
        });
    }

    if additions.is_empty() {
        return published
            .cloned()
            .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState));
    }

    let is_new_document = published.is_none();
    let mut merged = match published {
        Some(document) => {
            let mut document = document.clone();
            document.document_revision = document
                .document_revision
                .checked_add(1)
                .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::Overflow))?;
            document
        }
        None => empty_reviewed_document(seed),
    };
    let mut snapshot = match published_snapshot {
        Some(snapshot) => snapshot.clone(),
        None => empty_fact_snapshot(&additions[0].accepted.reviewed_fact_snapshot),
    };
    for addition in &additions {
        merged
            .items
            .extend(addition.accepted.reviewed_items.clone());
        append_fact_snapshot(&mut snapshot, &addition.accepted.reviewed_fact_snapshot);
        merged.index_stage.review_units.push(addition.unit.clone());
    }
    merged
        .items
        .sort_by(|left, right| left.item_id.cmp(&right.item_id));

    let highest_snapshot_revision = additions
        .iter()
        .map(|addition| addition.accepted.reviewed_fact_snapshot.revision)
        .fold(snapshot.revision, u64::max);
    snapshot.revision = if is_new_document {
        highest_snapshot_revision
    } else {
        highest_snapshot_revision
            .checked_add(1)
            .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::Overflow))?
    };
    snapshot.captured_at_unix_ms = additions
        .iter()
        .map(|addition| addition.accepted.reviewed_fact_snapshot.captured_at_unix_ms)
        .fold(snapshot.captured_at_unix_ms, u64::max);
    snapshot.requires_review = false;
    sort_fact_snapshot(&mut snapshot);
    snapshot
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    if !snapshot.is_review_complete() {
        return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
    }

    merged.index_stage.fact_snapshot = Some(snapshot.clone());
    merged
        .index_stage
        .review_units
        .sort_by(|left, right| left.unit_id.cmp(&right.unit_id));
    let snapshot_sha256 = snapshot
        .canonical_sha256()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    merged.index_stage.receipts = ResourceIndexStageReceipts {
        facts: Some(ResourceIndexFactsReceipt {
            receipt_id: format!("facts-publish-{snapshot_sha256}"),
            run_id: publish_run_id.to_owned(),
            status: ResourceIndexStageReceiptStatus::Completed,
            fact_snapshot_revision: snapshot.revision,
            fact_snapshot_sha256: snapshot_sha256,
            completed_at_unix_ms: published_at_unix_ms,
        }),
        classifications: Vec::new(),
        knowledge: Vec::new(),
    };
    let mut script_producers = merged.provenance.script_producers.clone();
    let mut semantic_producers = merged.provenance.semantic_producers.clone();
    for addition in &additions {
        collect_review_producers(
            addition.accepted,
            &mut script_producers,
            &mut semantic_producers,
        );
    }
    script_producers.sort();
    script_producers.dedup();
    semantic_producers.push(FACT_REVIEW_PUBLISH_PRODUCER_ID.to_owned());
    semantic_producers.sort();
    semantic_producers.dedup();
    merged.provenance = ResourceIndexDocumentProvenance {
        run_id: publish_run_id.to_owned(),
        pipeline_id: FACT_REVIEW_PUBLISH_PIPELINE_ID.to_owned(),
        pipeline_version: 1,
        script_producers,
        semantic_producers,
        committed_at_unix_ms: published_at_unix_ms,
    };
    merged
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    Ok(merged)
}

fn publish_reindexed_fact_payloads(
    published: &ResourceIndexDocument,
    accepted_payloads: &[ResourceIndexAcceptedFactReviewPayload],
    publish_run_id: &str,
    published_at_unix_ms: u64,
) -> Result<ResourceIndexDocument, ResourceIndexPendingReviewError> {
    published
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidPublishedDocument))?;
    if published_at_unix_ms < published.provenance.committed_at_unix_ms {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
        ));
    }
    let seed = &accepted_payloads[0].fact;
    for accepted in accepted_payloads {
        accepted.validate()?;
        validate_publish_time(accepted, published_at_unix_ms)?;
        validate_fact_context_compatibility(seed, &accepted.fact)?;
    }

    if accepted_payloads.len() == 1
        && document_already_proves_reviewed_payload(
            published,
            &accepted_payloads[0],
            publish_run_id,
        )?
    {
        return Ok(published.clone());
    }

    let current_snapshot = published
        .index_stage
        .fact_snapshot
        .as_ref()
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?;
    let current_scopes = build_resource_index_fact_review_scopes(&published.items)
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?;
    let current_scope_by_key = current_scopes
        .iter()
        .map(|scope| (scope.internal_group_key.as_str(), scope))
        .collect::<BTreeMap<_, _>>();
    let current_item_ids = published
        .items
        .iter()
        .map(|item| item.item_id.clone())
        .collect::<Vec<_>>();
    let current_document_sha256 = resource_index_document_canonical_sha256(published)?;
    let mut target_group_keys = BTreeSet::new();
    let mut target_item_ids = BTreeSet::new();
    let mut package_fact_owner = None;
    for accepted in accepted_payloads {
        let ResourceIndexFactPublicationIntent::ReplaceExisting(fence) =
            &accepted.fact.publication_intent
        else {
            unreachable!("replacement count checked");
        };
        validate_replacement_fence(
            published,
            current_snapshot,
            &current_scope_by_key,
            &current_item_ids,
            &current_document_sha256,
            fence,
        )?;
        if fence.replace_package_facts {
            if package_fact_owner.replace(accepted).is_some() {
                return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
            }
        } else if fact_snapshot_contains_package_facts(&accepted.reviewed_fact_snapshot) {
            return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
        }
        if !target_group_keys.insert(fence.target.internal_group_key.as_str())
            || fence
                .target
                .item_ids
                .iter()
                .any(|item_id| !target_item_ids.insert(item_id.as_str()))
        {
            return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
        }
    }
    let mut merged = published.clone();
    merged.document_revision = merged
        .document_revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::Overflow))?;
    let was_legacy = merged.index_stage.execution_mode.is_legacy_compatibility();
    let mut snapshot = current_snapshot.clone();
    let mut review_units = if was_legacy {
        synthesize_legacy_review_units(published, current_snapshot, &current_scopes)?
    } else {
        validate_published_review_document(published)?;
        published.index_stage.review_units.clone()
    };
    merged
        .items
        .retain(|item| !target_item_ids.contains(item.item_id.as_str()));
    remove_fact_snapshot_items(&mut snapshot, &target_item_ids, was_legacy);
    if package_fact_owner.is_some() {
        remove_fact_snapshot_package_facts(&mut snapshot);
    }
    review_units.retain(|unit| !target_group_keys.contains(unit.internal_group_key.as_str()));

    for accepted in accepted_payloads {
        let mut reviewed_unit = accepted.fact.review_unit.clone();
        reviewed_unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(
            &accepted.reviewed_fact_snapshot,
            &reviewed_unit.item_ids,
        )
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?;
        reviewed_unit.status = ResourceIndexFactReviewUnitStatus::Reviewed;
        reviewed_unit.reviewed_at_unix_ms = Some(published_at_unix_ms);
        merged.items.extend(accepted.reviewed_items.clone());
        append_fact_snapshot(&mut snapshot, &accepted.reviewed_fact_snapshot);
        review_units.push(reviewed_unit);
    }
    merged
        .items
        .sort_by(|left, right| left.item_id.cmp(&right.item_id));

    snapshot.schema_id = accepted_payloads[0]
        .reviewed_fact_snapshot
        .schema_id
        .clone();
    snapshot.schema_version = accepted_payloads[0].reviewed_fact_snapshot.schema_version;
    snapshot.revision = current_snapshot
        .revision
        .max(
            accepted_payloads
                .iter()
                .map(|accepted| accepted.reviewed_fact_snapshot.revision)
                .max()
                .unwrap_or(current_snapshot.revision),
        )
        .checked_add(1)
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::Overflow))?;
    snapshot.generation = seed.fact_snapshot.generation;
    snapshot.credential_revision = seed.fact_snapshot.credential_revision;
    snapshot.source_fingerprint_sha256 = seed.fact_snapshot.source_fingerprint_sha256.clone();
    snapshot.captured_at_unix_ms = snapshot.captured_at_unix_ms.max(
        accepted_payloads
            .iter()
            .map(|accepted| accepted.reviewed_fact_snapshot.captured_at_unix_ms)
            .max()
            .unwrap_or(snapshot.captured_at_unix_ms),
    );
    snapshot.requires_review = false;
    sort_fact_snapshot(&mut snapshot);
    snapshot
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;

    for unit in &mut review_units {
        unit.source_fingerprint_sha256 = snapshot.source_fingerprint_sha256.clone();
        unit.fact_generation = snapshot.generation;
        unit.unit_id = resource_index_fact_review_unit_id(
            &unit.origin_run_id,
            &snapshot.source_fingerprint_sha256,
            &unit.item_ids,
        )
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
        unit.unit_fact_sha256 =
            resource_index_fact_review_unit_sha256(&snapshot, &unit.item_ids)
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
        unit.validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    }
    review_units.sort_by(|left, right| left.unit_id.cmp(&right.unit_id));
    snapshot
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    if !reviewed_snapshot_is_publishable(&snapshot) {
        return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
    }

    if let Some(owner) = package_fact_owner {
        merged.source_snapshot = owner.fact.source_snapshot.clone();
        merged.package_script_facts = owner.fact.package_script_facts.clone();
        merged.package_semantics = owner.fact.package_semantics.clone();
    }
    merged.index_stage = ResourceIndexStageState {
        execution_mode: ResourceIndexStageExecutionMode::Automatic,
        fact_snapshot: Some(snapshot.clone()),
        boundary_review: Vec::new(),
        review_units,
        receipts: reviewed_facts_receipts(&snapshot, publish_run_id, published_at_unix_ms)?,
    };
    let mut script_producers = merged.provenance.script_producers.clone();
    let mut semantic_producers = merged.provenance.semantic_producers.clone();
    for accepted in accepted_payloads {
        collect_review_producers(accepted, &mut script_producers, &mut semantic_producers);
    }
    script_producers.sort();
    script_producers.dedup();
    semantic_producers.push(FACT_REVIEW_PUBLISH_PRODUCER_ID.to_owned());
    semantic_producers.sort();
    semantic_producers.dedup();
    merged.provenance = ResourceIndexDocumentProvenance {
        run_id: publish_run_id.to_owned(),
        pipeline_id: FACT_REVIEW_PUBLISH_PIPELINE_ID.to_owned(),
        pipeline_version: 2,
        script_producers,
        semantic_producers,
        committed_at_unix_ms: published_at_unix_ms,
    };
    merged
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    Ok(merged)
}

fn validate_replacement_fence(
    published: &ResourceIndexDocument,
    current_snapshot: &ResourceIndexFactSnapshot,
    current_scope_by_key: &BTreeMap<&str, &ResourceIndexFactReviewUnitScope>,
    current_item_ids: &[String],
    current_document_sha256: &str,
    fence: &ResourceIndexFactReplacementFence,
) -> Result<(), ResourceIndexPendingReviewError> {
    fence
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    let scope = current_scope_by_key
        .get(fence.target.internal_group_key.as_str())
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    let current_target_sha256 = current_snapshot
        .canonical_item_content_sha256(&fence.target.item_ids)
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    let package_facts_match = if fence.replace_package_facts {
        published
            .canonical_package_facts_sha256()
            .is_ok_and(|digest| {
                fence.expected_package_facts_sha256.as_deref() == Some(digest.as_str())
            })
    } else {
        true
    };
    if published.document_revision < fence.source_document_revision
        || current_item_ids != fence.source_item_ids
        || scope.item_ids != fence.target.item_ids
        || current_target_sha256 != fence.target.expected_fact_sha256
        || published.document_revision == fence.source_document_revision
            && current_document_sha256 != fence.source_document_sha256
        || !package_facts_match
    {
        return Err(error(ResourceIndexPendingReviewErrorKind::MergeConflict));
    }
    Ok(())
}

fn document_already_proves_reviewed_payload(
    published: &ResourceIndexDocument,
    accepted: &ResourceIndexAcceptedFactReviewPayload,
    publish_run_id: &str,
) -> Result<bool, ResourceIndexPendingReviewError> {
    if published.provenance.run_id != publish_run_id
        || published
            .index_stage
            .receipts
            .facts
            .as_ref()
            .is_none_or(|receipt| receipt.run_id != publish_run_id)
    {
        return Ok(false);
    }
    let reviewed_sha256 = resource_index_fact_review_unit_sha256(
        &accepted.reviewed_fact_snapshot,
        &accepted.fact.review_unit.item_ids,
    )
    .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidAcceptedPayload))?;
    Ok(published.index_stage.review_units.iter().any(|unit| {
        unit.unit_id == accepted.fact.review_unit.unit_id
            && unit.item_ids == accepted.fact.review_unit.item_ids
            && unit.internal_group_key == accepted.fact.review_unit.internal_group_key
            && unit.unit_fact_sha256 == reviewed_sha256
            && unit.status == ResourceIndexFactReviewUnitStatus::Reviewed
    }))
}

fn synthesize_legacy_review_units(
    published: &ResourceIndexDocument,
    snapshot: &ResourceIndexFactSnapshot,
    scopes: &[ResourceIndexFactReviewUnitScope],
) -> Result<Vec<ResourceIndexFactReviewUnit>, ResourceIndexPendingReviewError> {
    let reviewed_at = published.provenance.committed_at_unix_ms;
    let mut units = Vec::with_capacity(scopes.len());
    for scope in scopes {
        let unit = ResourceIndexFactReviewUnit {
            unit_id: resource_index_fact_review_unit_id(
                &published.provenance.run_id,
                &snapshot.source_fingerprint_sha256,
                &scope.item_ids,
            )
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?,
            unit_fact_sha256: resource_index_fact_review_unit_sha256(snapshot, &scope.item_ids)
                .map_err(|_| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?,
            source_fingerprint_sha256: snapshot.source_fingerprint_sha256.clone(),
            fact_generation: snapshot.generation,
            origin_run_id: published.provenance.run_id.clone(),
            completed_at_unix_ms: reviewed_at,
            status: ResourceIndexFactReviewUnitStatus::Reviewed,
            reviewed_at_unix_ms: Some(reviewed_at),
            item_ids: scope.item_ids.clone(),
            containing_group: scope.containing_group.clone(),
            internal_group_key: scope.internal_group_key.clone(),
        };
        unit.validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?;
        units.push(unit);
    }
    Ok(units)
}

fn remove_fact_snapshot_items(
    snapshot: &mut ResourceIndexFactSnapshot,
    item_ids: &BTreeSet<&str>,
    drop_package_legacy_facts: bool,
) {
    let retain_item = |item_id: Option<&String>| {
        item_id.is_some_and(|item_id| !item_ids.contains(item_id.as_str()))
            || item_id.is_none() && !drop_package_legacy_facts
    };
    snapshot
        .item_ids
        .retain(|item_id| !item_ids.contains(item_id.as_str()));
    snapshot
        .required_facts
        .retain(|fact| retain_item(fact.item_id.as_ref()));
    snapshot
        .script_values
        .retain(|fact| retain_item(fact.item_id.as_ref()));
    snapshot
        .generated_values
        .retain(|fact| retain_item(fact.item_id.as_ref()));
    snapshot
        .human_overrides
        .retain(|fact| retain_item(fact.item_id.as_ref()));
    snapshot
        .classifications
        .retain(|classification| !item_ids.contains(classification.item_id.as_str()));
}

fn fact_snapshot_contains_package_facts(snapshot: &ResourceIndexFactSnapshot) -> bool {
    snapshot
        .required_facts
        .iter()
        .any(|fact| fact.item_id.is_none())
        || snapshot
            .script_values
            .iter()
            .any(|fact| fact.item_id.is_none())
        || snapshot
            .generated_values
            .iter()
            .any(|fact| fact.item_id.is_none())
        || snapshot
            .human_overrides
            .iter()
            .any(|fact| fact.item_id.is_none())
}

fn remove_fact_snapshot_package_facts(snapshot: &mut ResourceIndexFactSnapshot) {
    snapshot
        .required_facts
        .retain(|fact| fact.item_id.is_some());
    snapshot.script_values.retain(|fact| fact.item_id.is_some());
    snapshot
        .generated_values
        .retain(|fact| fact.item_id.is_some());
    snapshot
        .human_overrides
        .retain(|fact| fact.item_id.is_some());
}

fn reviewed_facts_receipts(
    snapshot: &ResourceIndexFactSnapshot,
    publish_run_id: &str,
    published_at_unix_ms: u64,
) -> Result<ResourceIndexStageReceipts, ResourceIndexPendingReviewError> {
    let snapshot_sha256 = snapshot
        .canonical_sha256()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::MergeConflict))?;
    Ok(ResourceIndexStageReceipts {
        facts: Some(ResourceIndexFactsReceipt {
            receipt_id: format!("facts-publish-{snapshot_sha256}"),
            run_id: publish_run_id.to_owned(),
            status: ResourceIndexStageReceiptStatus::Completed,
            fact_snapshot_revision: snapshot.revision,
            fact_snapshot_sha256: snapshot_sha256,
            completed_at_unix_ms: published_at_unix_ms,
        }),
        classifications: Vec::new(),
        knowledge: Vec::new(),
    })
}

pub fn resource_index_document_canonical_sha256(
    document: &ResourceIndexDocument,
) -> Result<String, ResourceIndexPendingReviewError> {
    document
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidPublishedDocument))?;
    let encoded = crate::encode_resource_index_document(document)
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::EncodingFailed))?;
    Ok(sha256_hex(&encoded))
}

pub(crate) fn validate_published_review_document(
    published: &ResourceIndexDocument,
) -> Result<(), ResourceIndexPendingReviewError> {
    published
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidPublishedDocument))?;
    let snapshot = published
        .index_stage
        .fact_snapshot
        .as_ref()
        .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::UnsupportedMergeState))?;
    if published.items.is_empty()
        || published
            .index_stage
            .execution_mode
            .is_legacy_compatibility()
        || published.index_stage.execution_mode
            == ResourceIndexStageExecutionMode::ClassificationPipeline
        || !published.index_stage.boundary_review.is_empty()
        || published.index_stage.review_units.is_empty()
        || published
            .index_stage
            .review_units
            .iter()
            .any(|unit| unit.status != ResourceIndexFactReviewUnitStatus::Reviewed)
        || snapshot.requires_review
        || !reviewed_snapshot_is_publishable(snapshot)
        || published
            .index_stage
            .receipts
            .facts
            .as_ref()
            .is_none_or(|receipt| receipt.status != ResourceIndexStageReceiptStatus::Completed)
        || !published.index_stage.receipts.classifications.is_empty()
        || !published.index_stage.receipts.knowledge.is_empty()
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
        ));
    }
    Ok(())
}

fn validate_publish_time(
    accepted: &ResourceIndexAcceptedFactReviewPayload,
    published_at_unix_ms: u64,
) -> Result<(), ResourceIndexPendingReviewError> {
    let fact = &accepted.fact;
    let snapshot = &accepted.reviewed_fact_snapshot;
    let snapshot_time_is_future = snapshot
        .script_values
        .iter()
        .map(|value| value.provenance.recorded_at_unix_ms)
        .chain(
            snapshot
                .generated_values
                .iter()
                .map(|value| value.provenance.recorded_at_unix_ms),
        )
        .chain(
            snapshot
                .human_overrides
                .iter()
                .map(|value| value.provenance.recorded_at_unix_ms),
        )
        .chain(snapshot.classifications.iter().flat_map(|classification| {
            std::iter::once(classification.generated.provenance.recorded_at_unix_ms).chain(
                classification
                    .human_override
                    .iter()
                    .map(|value| value.provenance.recorded_at_unix_ms),
            )
        }))
        .any(|recorded_at| recorded_at > published_at_unix_ms);
    if fact.source_snapshot.captured_at_unix_ms > published_at_unix_ms
        || fact.package_script_facts.observed_at_unix_ms > published_at_unix_ms
        || fact.review_unit.completed_at_unix_ms > published_at_unix_ms
        || fact.facts_receipt.completed_at_unix_ms > published_at_unix_ms
        || snapshot.captured_at_unix_ms > published_at_unix_ms
        || snapshot_time_is_future
        || fact
            .package_semantics
            .provenance
            .as_ref()
            .is_some_and(|provenance| provenance.generated_at_unix_ms > published_at_unix_ms)
        || accepted.reviewed_items.iter().any(|item| {
            item.script_facts.inspected_at_unix_ms > published_at_unix_ms
                || item
                    .llm_semantics
                    .provenance
                    .as_ref()
                    .is_some_and(|provenance| {
                        provenance.generated_at_unix_ms > published_at_unix_ms
                    })
        })
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::UnsupportedMergeState,
        ));
    }
    Ok(())
}

fn validate_fact_context_compatibility(
    left: &ResourceIndexPendingFactReviewPayload,
    right: &ResourceIndexPendingFactReviewPayload,
) -> Result<(), ResourceIndexPendingReviewError> {
    if left.source_snapshot.package_name != right.source_snapshot.package_name
        || left.source_snapshot.credential_revision != right.source_snapshot.credential_revision
        || left.source_snapshot.folder_modified_at_unix_ms
            != right.source_snapshot.folder_modified_at_unix_ms
        || left.source_snapshot.total_size_bytes != right.source_snapshot.total_size_bytes
        || left.fact_snapshot.source_fingerprint_sha256
            != right.fact_snapshot.source_fingerprint_sha256
        || left.fact_snapshot.generation != right.fact_snapshot.generation
        || !same_package_script_facts(&left.package_script_facts, &right.package_script_facts)
        || !same_package_semantics(&left.package_semantics, &right.package_semantics)
    {
        return Err(error(ResourceIndexPendingReviewErrorKind::SourceMismatch));
    }
    Ok(())
}

fn empty_reviewed_document(seed: &ResourceIndexPendingFactReviewPayload) -> ResourceIndexDocument {
    ResourceIndexDocument {
        schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        document_revision: 1,
        source_snapshot: seed.source_snapshot.clone(),
        package_script_facts: seed.package_script_facts.clone(),
        package_semantics: seed.package_semantics.clone(),
        items: Vec::new(),
        artifact_refs: Vec::new(),
        orphaned_artifacts: Vec::new(),
        published_sections: Vec::new(),
        index_stage: ResourceIndexStageState {
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            fact_snapshot: None,
            boundary_review: Vec::new(),
            review_units: Vec::new(),
            receipts: ResourceIndexStageReceipts::default(),
        },
        provenance: ResourceIndexDocumentProvenance {
            run_id: seed.review_unit.origin_run_id.clone(),
            pipeline_id: FACT_REVIEW_PUBLISH_PIPELINE_ID.to_owned(),
            pipeline_version: 1,
            script_producers: Vec::new(),
            semantic_producers: Vec::new(),
            committed_at_unix_ms: seed.review_unit.completed_at_unix_ms,
        },
    }
}

fn empty_fact_snapshot(seed: &ResourceIndexFactSnapshot) -> ResourceIndexFactSnapshot {
    let mut snapshot = seed.clone();
    snapshot.item_ids.clear();
    snapshot.required_facts.clear();
    snapshot.script_values.clear();
    snapshot.generated_values.clear();
    snapshot.human_overrides.clear();
    snapshot.classifications.clear();
    snapshot.requires_review = false;
    snapshot
}

fn collect_review_producers(
    accepted: &ResourceIndexAcceptedFactReviewPayload,
    script_producers: &mut Vec<String>,
    semantic_producers: &mut Vec<String>,
) {
    script_producers.push(accepted.fact.package_script_facts.extractor_id.clone());
    script_producers.extend(
        accepted
            .reviewed_fact_snapshot
            .script_values
            .iter()
            .map(|value| value.provenance.producer_id.clone()),
    );
    semantic_producers.extend(
        accepted
            .fact
            .package_semantics
            .provenance
            .iter()
            .map(|provenance| provenance.producer.clone()),
    );
    semantic_producers.extend(accepted.reviewed_items.iter().filter_map(|item| {
        item.llm_semantics
            .provenance
            .as_ref()
            .map(|provenance| provenance.producer.clone())
    }));
    semantic_producers.extend(
        accepted
            .reviewed_fact_snapshot
            .generated_values
            .iter()
            .map(|value| value.provenance.producer_id.clone()),
    );
    semantic_producers.extend(
        accepted
            .reviewed_fact_snapshot
            .human_overrides
            .iter()
            .map(|value| value.provenance.producer_id.clone()),
    );
    for classification in &accepted.reviewed_fact_snapshot.classifications {
        semantic_producers.push(classification.generated.provenance.producer_id.clone());
        if let Some(override_value) = &classification.human_override {
            semantic_producers.push(override_value.provenance.producer_id.clone());
        }
    }
}

fn reviewed_snapshot_is_publishable(snapshot: &ResourceIndexFactSnapshot) -> bool {
    if snapshot.is_review_complete() {
        return true;
    }
    let overrides = snapshot
        .human_overrides
        .iter()
        .map(|fact| {
            (
                (fact.item_id.as_deref(), fact.value.field_id.as_str()),
                fact.value.status,
            )
        })
        .collect::<BTreeMap<_, _>>();
    snapshot.generated_values.iter().all(|fact| {
        let effective = overrides
            .get(&(fact.item_id.as_deref(), fact.value.field_id.as_str()))
            .copied()
            .unwrap_or(fact.value.status);
        if fact.provenance.kind == ResourceIndexFactProvenanceKind::LegacyImport {
            effective.is_terminal()
        } else {
            effective.passes_review()
        }
    }) && snapshot.classifications.iter().all(|classification| {
        let effective = classification.effective();
        if classification.generated.provenance.kind == ResourceIndexFactProvenanceKind::LegacyImport
            && classification.human_override.is_none()
        {
            effective.status.is_terminal()
        } else {
            effective.status == yichen_contracts::ResourceIndexFieldValueStatus::Known
                && effective
                    .classification_id
                    .as_ref()
                    .is_some_and(|classification_id| !classification_id.trim().is_empty())
        }
    })
}

fn validate_full_item_projection(
    items: &[ResourceManagerResourceItem],
    snapshot: &ResourceIndexFactSnapshot,
) -> Result<(), ResourceIndexPendingReviewError> {
    if items.is_empty()
        || items
            .windows(2)
            .any(|pair| pair[0].item_id >= pair[1].item_id)
        || items
            .iter()
            .map(|item| item.item_id.as_str())
            .ne(snapshot.item_ids.iter().map(String::as_str))
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    for item in items {
        item.validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    }
    Ok(())
}

fn validate_review_unit_against_full_projection(
    items: &[ResourceManagerResourceItem],
    snapshot: &ResourceIndexFactSnapshot,
    scopes: &[ResourceIndexFactReviewUnitScope],
    unit: &ResourceIndexFactReviewUnit,
) -> Result<(), ResourceIndexPendingReviewError> {
    let expected_units = build_resource_index_fact_review_units(
        items,
        snapshot,
        scopes,
        &unit.origin_run_id,
        unit.completed_at_unix_ms,
    )
    .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    let expected = expected_units
        .iter()
        .find(|candidate| candidate.internal_group_key == unit.internal_group_key);
    if expected != Some(unit) {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    Ok(())
}

fn select_items(
    items: &[ResourceManagerResourceItem],
    item_ids: &[String],
) -> Result<Vec<ResourceManagerResourceItem>, ResourceIndexPendingReviewError> {
    item_ids
        .iter()
        .map(|item_id| {
            items
                .binary_search_by(|item| item.item_id.cmp(item_id))
                .ok()
                .map(|index| items[index].clone())
                .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))
        })
        .collect()
}

fn subset_fact_snapshot(
    snapshot: &ResourceIndexFactSnapshot,
    item_ids: &[String],
    owns_package_facts: bool,
) -> Result<ResourceIndexFactSnapshot, ResourceIndexPendingReviewError> {
    let selected = |item_id: Option<&String>| match item_id {
        Some(item_id) => item_ids.binary_search(item_id).is_ok(),
        None => owns_package_facts,
    };
    let mut subset = snapshot.clone();
    subset.item_ids = item_ids.to_vec();
    subset
        .required_facts
        .retain(|fact| selected(fact.item_id.as_ref()));
    subset
        .script_values
        .retain(|fact| selected(fact.item_id.as_ref()));
    subset
        .generated_values
        .retain(|fact| selected(fact.item_id.as_ref()));
    subset
        .human_overrides
        .retain(|fact| selected(fact.item_id.as_ref()));
    subset
        .classifications
        .retain(|classification| item_ids.binary_search(&classification.item_id).is_ok());
    subset
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    Ok(subset)
}

fn validate_unit_containment(
    items: &[ResourceManagerResourceItem],
    unit: &ResourceIndexFactReviewUnit,
    scope: &ResourceIndexFactReviewUnitScope,
) -> Result<(), ResourceIndexPendingReviewError> {
    if scope.item_ids != unit.item_ids
        || scope.containing_group != unit.containing_group
        || scope.internal_group_key != unit.internal_group_key
        || scope.item_ids.len() != scope.boundary_relative_paths.len()
        || scope.internal_group_key
            != resource_index_fact_review_internal_group_key(
                scope.containing_group.as_deref(),
                &scope.boundary_relative_paths,
            )
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    let mut observed_paths = BTreeSet::new();
    for item in items {
        let mut boundaries = item
            .source_refs
            .iter()
            .filter(|source_ref| source_ref.role == "resource_boundary");
        let boundary_path = boundaries
            .next()
            .map(|source_ref| source_ref.relative_ref.as_str())
            .filter(|_| boundaries.next().is_none())
            .ok_or_else(|| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        if item.containing_group != scope.containing_group
            || scope
                .boundary_relative_paths
                .binary_search_by(|path| path.as_str().cmp(boundary_path))
                .is_err()
            || !observed_paths.insert(boundary_path)
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
    }
    if observed_paths
        != scope
            .boundary_relative_paths
            .iter()
            .map(String::as_str)
            .collect()
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    Ok(())
}

fn validate_refill_history(
    payload: &ResourceIndexPendingFactReviewPayload,
) -> Result<(), ResourceIndexPendingReviewError> {
    if payload.refill_history.len() > RESOURCE_INDEX_REVIEW_MAX_REFILL_HISTORY {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    let mut run_ids = BTreeSet::new();
    let mut input_digests = BTreeSet::new();
    let mut previous_completed_at = 0;
    for audit in &payload.refill_history {
        audit
            .validate()
            .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
        if audit.unit_id != payload.review_unit.unit_id
            || audit.origin_run_id != payload.review_unit.origin_run_id
            || audit.source_fingerprint_sha256 != payload.review_unit.source_fingerprint_sha256
            || audit.item_ids != payload.review_unit.item_ids
            || audit.completed_at_unix_ms < previous_completed_at
            || !run_ids.insert(audit.refill_run_id.as_str())
            || !input_digests.insert(audit.input_payload_sha256.as_str())
        {
            return Err(error(
                ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
            ));
        }
        previous_completed_at = audit.completed_at_unix_ms;
    }
    if payload
        .refill_history
        .last()
        .is_some_and(|audit| audit.completed_at_unix_ms != payload.review_unit.completed_at_unix_ms)
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    Ok(())
}

fn validate_review_draft(
    payload: &ResourceIndexPendingFactReviewPayload,
) -> Result<(), ResourceIndexPendingReviewError> {
    let Some(draft) = &payload.review_draft else {
        return Ok(());
    };
    draft
        .validate()
        .map_err(|_| error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload))?;
    if draft.unit_id != payload.review_unit.unit_id
        || draft.item_ids != payload.review_unit.item_ids
        || draft.base_automatic_payload_sha256 != pending_fact_automatic_sha256(payload)?
        || payload.refill_history.is_empty()
            && draft.updated_at_unix_ms < payload.review_unit.completed_at_unix_ms
        || draft.decision.field_overrides.iter().any(|patch| {
            patch.provenance.recorded_at_unix_ms > draft.updated_at_unix_ms
                || !payload.fact_snapshot.generated_values.iter().any(|value| {
                    value.item_id == patch.item_id && value.value.field_id == patch.field_id
                })
        })
        || draft.decision.classification_overrides.iter().any(|patch| {
            patch.provenance.recorded_at_unix_ms > draft.updated_at_unix_ms
                || !payload
                    .fact_snapshot
                    .classifications
                    .iter()
                    .any(|value| value.item_id == patch.item_id)
        })
        || draft.decision.item_instruction_updates.iter().any(|patch| {
            !payload
                .items
                .iter()
                .any(|item| item.item_id == patch.item_id)
        })
        || draft.cleared_field_keys.iter().any(|key| {
            !payload
                .fact_snapshot
                .generated_values
                .iter()
                .any(|value| value.item_id == key.item_id && value.value.field_id == key.field_id)
        })
        || draft.cleared_classification_item_ids.iter().any(|item_id| {
            !payload
                .fact_snapshot
                .classifications
                .iter()
                .any(|value| value.item_id == *item_id)
        })
        || !review_draft_acknowledgements_are_complete(payload, draft)
    {
        return Err(error(
            ResourceIndexPendingReviewErrorKind::InvalidFactPayload,
        ));
    }
    Ok(())
}

fn review_draft_acknowledgements_are_complete(
    payload: &ResourceIndexPendingFactReviewPayload,
    draft: &ResourceIndexReviewFactDraft,
) -> bool {
    let Some(acknowledgements) = &draft.review_acknowledgements else {
        return true;
    };
    if !acknowledgements.confirmed_standalone_item_ids.is_empty()
        && payload.review_unit.containing_group.is_some()
    {
        return false;
    }
    if acknowledgements
        .confirmed_standalone_item_ids
        .iter()
        .any(|item_id| !review_draft_row_is_complete(payload, draft, Some(item_id.as_str())))
    {
        return false;
    }
    if !acknowledgements.package_facts_confirmed {
        return true;
    }
    let has_package_facts = payload
        .fact_snapshot
        .required_facts
        .iter()
        .any(|key| key.item_id.is_none())
        || payload
            .fact_snapshot
            .generated_values
            .iter()
            .any(|value| value.item_id.is_none());
    has_package_facts && review_draft_row_is_complete(payload, draft, None)
}

fn review_draft_row_is_complete(
    payload: &ResourceIndexPendingFactReviewPayload,
    draft: &ResourceIndexReviewFactDraft,
    item_id: Option<&str>,
) -> bool {
    let same_item = |candidate: Option<&String>| candidate.map(String::as_str) == item_id;
    let field_override = |field_id: &str| {
        draft
            .decision
            .field_overrides
            .iter()
            .find(|patch| same_item(patch.item_id.as_ref()) && patch.field_id == field_id)
    };
    let field_is_cleared = |field_id: &str| {
        draft
            .cleared_field_keys
            .iter()
            .any(|key| same_item(key.item_id.as_ref()) && key.field_id == field_id)
    };
    let available_fields = payload
        .fact_snapshot
        .script_values
        .iter()
        .filter(|value| same_item(value.item_id.as_ref()))
        .map(|value| value.value.field_id.as_str())
        .chain(
            payload
                .fact_snapshot
                .generated_values
                .iter()
                .filter(|value| same_item(value.item_id.as_ref()))
                .map(|value| value.value.field_id.as_str()),
        )
        .collect::<BTreeSet<_>>();
    if payload
        .fact_snapshot
        .required_facts
        .iter()
        .filter(|key| same_item(key.item_id.as_ref()))
        .any(|key| {
            field_is_cleared(&key.field_id)
                || field_override(&key.field_id).map_or_else(
                    || !available_fields.contains(key.field_id.as_str()),
                    |patch| {
                        patch
                            .replacement
                            .as_ref()
                            .is_none_or(|replacement| !replacement.status.passes_review())
                    },
                )
        })
        || payload
            .fact_snapshot
            .generated_values
            .iter()
            .filter(|value| same_item(value.item_id.as_ref()))
            .any(|value| {
                field_is_cleared(&value.value.field_id)
                    || field_override(&value.value.field_id).map_or_else(
                        || !value.value.status.passes_review(),
                        |patch| {
                            patch
                                .replacement
                                .as_ref()
                                .is_none_or(|replacement| !replacement.status.passes_review())
                        },
                    )
            })
    {
        return false;
    }
    let Some(item_id) = item_id else {
        return true;
    };
    let Some(classification) = payload
        .fact_snapshot
        .classifications
        .iter()
        .find(|candidate| candidate.item_id == item_id)
    else {
        return false;
    };
    if draft
        .cleared_classification_item_ids
        .binary_search_by(|candidate| candidate.as_str().cmp(item_id))
        .is_ok()
    {
        return false;
    }
    let effective = draft
        .decision
        .classification_overrides
        .iter()
        .find(|patch| patch.item_id == item_id)
        .and_then(|patch| patch.replacement.as_ref())
        .unwrap_or(&classification.generated);
    effective.status == yichen_contracts::ResourceIndexFieldValueStatus::Known
        && effective
            .classification_id
            .as_ref()
            .is_some_and(|classification_id| !classification_id.trim().is_empty())
}

fn refill_run_target_matches(
    history: &[ResourceIndexReviewRefillAuditEntry],
    run_id: &str,
    target: &ResourceIndexReviewRefillTarget,
) -> bool {
    history
        .iter()
        .any(|audit| audit.refill_run_id == run_id && audit.targets.binary_search(target).is_ok())
}

fn fact_runs_match(
    snapshot: &ResourceIndexFactSnapshot,
    origin_run_id: &str,
    history: &[ResourceIndexReviewRefillAuditEntry],
) -> bool {
    snapshot.generated_values.iter().all(|fact| {
        if fact.provenance.kind == ResourceIndexFactProvenanceKind::ReviewPending {
            return fact.provenance.run_id.is_none();
        }
        let Some(run_id) = fact.provenance.run_id.as_deref() else {
            return false;
        };
        run_id == origin_run_id
            || refill_run_target_matches(
                history,
                run_id,
                &ResourceIndexReviewRefillTarget::Field {
                    item_id: fact.item_id.clone(),
                    field_id: fact.value.field_id.clone(),
                },
            )
    }) && snapshot.script_values.iter().all(|fact| {
        fact.provenance
            .run_id
            .as_deref()
            .is_none_or(|run_id| run_id == origin_run_id)
    }) && snapshot.classifications.iter().all(|classification| {
        if classification.generated.provenance.kind
            == ResourceIndexFactProvenanceKind::ReviewPending
        {
            return classification.generated.provenance.run_id.is_none();
        }
        let Some(run_id) = classification.generated.provenance.run_id.as_deref() else {
            return false;
        };
        run_id == origin_run_id
            || refill_run_target_matches(
                history,
                run_id,
                &ResourceIndexReviewRefillTarget::Classification {
                    item_id: classification.item_id.clone(),
                },
            )
    })
}

fn item_runs_match(items: &[ResourceManagerResourceItem], origin_run_id: &str) -> bool {
    items.iter().all(|item| {
        item.llm_semantics
            .provenance
            .as_ref()
            .is_none_or(|provenance| provenance.run_id == origin_run_id)
    })
}

fn reviewed_items_preserve_automatic_base(
    pending: &[ResourceManagerResourceItem],
    reviewed: &[ResourceManagerResourceItem],
) -> bool {
    pending.len() == reviewed.len()
        && pending.iter().zip(reviewed).all(|(pending, reviewed)| {
            let mut expected = pending.clone();
            expected.indexing_note = reviewed.indexing_note.clone();
            expected == *reviewed && reviewed.validate().is_ok()
        })
}

fn reviewed_snapshot_preserves_automatic_base(
    pending: &ResourceIndexFactSnapshot,
    reviewed: &ResourceIndexFactSnapshot,
) -> bool {
    pending.schema_id == reviewed.schema_id
        && pending.schema_version == reviewed.schema_version
        && reviewed.revision >= pending.revision
        && pending.generation == reviewed.generation
        && pending.credential_revision == reviewed.credential_revision
        && pending.source_fingerprint_sha256 == reviewed.source_fingerprint_sha256
        && pending.item_ids == reviewed.item_ids
        && pending.required_facts == reviewed.required_facts
        && pending.script_values == reviewed.script_values
        && pending.generated_values == reviewed.generated_values
        && pending.classifications.len() == reviewed.classifications.len()
        && pending
            .classifications
            .iter()
            .zip(&reviewed.classifications)
            .all(|(pending, reviewed)| {
                pending.item_id == reviewed.item_id
                    && pending.generated == reviewed.generated
                    && pending.human_override.is_none()
            })
        && reviewed.captured_at_unix_ms >= pending.captured_at_unix_ms
}

fn reviewed_snapshot_resolves_draft_tombstones(
    draft: Option<&ResourceIndexReviewFactDraft>,
    reviewed: &ResourceIndexFactSnapshot,
) -> bool {
    draft.is_none_or(|draft| {
        draft.cleared_field_keys.iter().all(|key| {
            reviewed.human_overrides.iter().any(|value| {
                value.item_id == key.item_id
                    && value.value.field_id == key.field_id
                    && value.value.status.passes_review()
            })
        }) && draft.cleared_classification_item_ids.iter().all(|item_id| {
            reviewed.classifications.iter().any(|classification| {
                classification.item_id == *item_id
                    && classification
                        .human_override
                        .as_ref()
                        .is_some_and(|value| value.status.passes_review())
            })
        })
    })
}

fn validate_merge_compatibility(
    published: &ResourceIndexDocument,
    published_snapshot: &ResourceIndexFactSnapshot,
    pending: &ResourceIndexPendingFactReviewPayload,
) -> Result<(), ResourceIndexPendingReviewError> {
    if pending.source_snapshot.package_name != published.source_snapshot.package_name
        || pending.source_snapshot.credential_revision
            != published.source_snapshot.credential_revision
        || pending.source_snapshot.folder_modified_at_unix_ms
            != published.source_snapshot.folder_modified_at_unix_ms
        || pending.source_snapshot.total_size_bytes != published.source_snapshot.total_size_bytes
        || pending.fact_snapshot.source_fingerprint_sha256
            != published_snapshot.source_fingerprint_sha256
        || pending.fact_snapshot.generation != published_snapshot.generation
        || !same_package_script_facts(
            &pending.package_script_facts,
            &published.package_script_facts,
        )
        || !same_package_semantics(&pending.package_semantics, &published.package_semantics)
    {
        return Err(error(ResourceIndexPendingReviewErrorKind::SourceMismatch));
    }
    Ok(())
}

fn same_package_script_facts(
    left: &ResourceManagerPackageScriptFacts,
    right: &ResourceManagerPackageScriptFacts,
) -> bool {
    left.boundary_kind == right.boundary_kind
        && left.primary_entry_ref == right.primary_entry_ref
        && left.folder_modified_at_unix_ms == right.folder_modified_at_unix_ms
        && left.indexed_folder_modified_at_unix_ms == right.indexed_folder_modified_at_unix_ms
        && left.total_size_bytes == right.total_size_bytes
        && left.extractor_id == right.extractor_id
        && left.extractor_version == right.extractor_version
        && left.completeness == right.completeness
}

fn same_package_semantics(
    left: &ResourceManagerPackageLlmSemantics,
    right: &ResourceManagerPackageLlmSemantics,
) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    left.provenance = None;
    right.provenance = None;
    left == right
}

fn append_fact_snapshot(
    target: &mut ResourceIndexFactSnapshot,
    source: &ResourceIndexFactSnapshot,
) {
    target.item_ids.extend(source.item_ids.clone());
    target.required_facts.extend(source.required_facts.clone());
    target.script_values.extend(source.script_values.clone());
    target
        .generated_values
        .extend(source.generated_values.clone());
    target
        .human_overrides
        .extend(source.human_overrides.clone());
    target
        .classifications
        .extend(source.classifications.clone());
}

fn sort_fact_snapshot(snapshot: &mut ResourceIndexFactSnapshot) {
    snapshot.item_ids.sort();
    snapshot.required_facts.sort();
    snapshot.script_values.sort_by(|left, right| {
        (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
    });
    snapshot.generated_values.sort_by(|left, right| {
        (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
    });
    snapshot.human_overrides.sort_by(|left, right| {
        (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
    });
    snapshot
        .classifications
        .sort_by(|left, right| left.item_id.cmp(&right.item_id));
}

fn pending_fact_receipt_id(unit_id: &str) -> String {
    format!("{unit_id}-facts")
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

const fn error(kind: ResourceIndexPendingReviewErrorKind) -> ResourceIndexPendingReviewError {
    ResourceIndexPendingReviewError { kind }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        LlmWebSearchProvider, RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID,
        RESOURCE_INDEX_STAGE_SCHEMA_VERSION, ResourceBoundaryKind, ResourceIndexClassificationFact,
        ResourceIndexClassificationValue, ResourceIndexFactKey, ResourceIndexFactProvenance,
        ResourceIndexFactProvenanceKind, ResourceIndexFieldValue, ResourceIndexFieldValueStatus,
        ResourceIndexGeneratedFactValue, ResourceIndexHumanFactOverride,
        ResourceIndexReviewFactAcknowledgements, ResourceIndexReviewFactDecision,
        ResourceIndexReviewSearchDiagnostic, ResourceIndexReviewSearchDiagnostics,
        ResourceIndexReviewSearchKind, ResourceIndexReviewSearchOutcome,
        ResourceIndexReviewSearchQueryOrigin, ResourceIndexReviewSearchRelevanceMode,
        ResourceIndexReviewSearchResultDisposition, ResourceIndexReviewSearchResultSummary,
        ResourceIndexScriptFactValue, ResourceManagerFactCompleteness,
        ResourceManagerItemLlmSemantics, ResourceManagerItemScriptFacts,
        ResourceManagerSemanticProvenance, ResourceManagerSourceRef,
    };

    use crate::build_resource_index_fact_review_units;
    use crate::resource_boundary_index::{
        ResourceBoundaryObservedFence, ResourceBoundaryReviewEntry as BoundaryReviewEntry,
        resource_boundary_source_fingerprint_sha256,
    };

    use super::*;

    fn provenance(run_id: &str) -> ResourceIndexFactProvenance {
        ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_model".to_owned(),
            run_id: Some(run_id.to_owned()),
            model_ref: Some("ollama/model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: 10,
        }
    }

    fn snapshot(
        item_ids: &[&str],
        source_seed: char,
        run_id: &str,
        generation: u64,
    ) -> ResourceIndexFactSnapshot {
        let item_ids = item_ids
            .iter()
            .map(|item_id| (*item_id).to_owned())
            .collect::<Vec<_>>();
        ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 1,
            generation,
            credential_revision: 1,
            source_fingerprint_sha256: source_seed.to_string().repeat(64),
            item_ids: item_ids.clone(),
            required_facts: std::iter::once(ResourceIndexFactKey {
                item_id: None,
                field_id: "package.total_size_bytes".to_owned(),
            })
            .chain(item_ids.iter().map(|item_id| ResourceIndexFactKey {
                item_id: Some(item_id.clone()),
                field_id: "identity.title".to_owned(),
            }))
            .collect(),
            script_values: vec![ResourceIndexScriptFactValue {
                item_id: None,
                value: ResourceIndexFieldValue {
                    field_id: "package.total_size_bytes".to_owned(),
                    status: ResourceIndexFieldValueStatus::Known,
                    values: vec![json!(3)],
                    evidence_urls: Vec::new(),
                },
                provenance: ResourceIndexFactProvenance {
                    kind: ResourceIndexFactProvenanceKind::Script,
                    producer_id: "resource.test".to_owned(),
                    run_id: Some(run_id.to_owned()),
                    model_ref: None,
                    source_urls: Vec::new(),
                    recorded_at_unix_ms: 10,
                },
            }],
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
                    provenance: provenance(run_id),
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
                        provenance: provenance(run_id),
                    },
                    human_override: None,
                })
                .collect(),
            requires_review: true,
            captured_at_unix_ms: 10,
        }
    }

    fn item(item_id: &str, containing_group: Option<&str>) -> ResourceManagerResourceItem {
        let boundary_path = containing_group.map_or_else(
            || format!("{item_id}.bin"),
            |group| format!("{group}/{item_id}.bin"),
        );
        ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec![format!("{item_id}.bin")],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: containing_group.map(str::to_owned),
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: boundary_path,
                role: "resource_boundary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: None,
                inspected_at_unix_ms: 5,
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

    fn review_scopes(
        items: &[ResourceManagerResourceItem],
    ) -> Vec<ResourceIndexFactReviewUnitScope> {
        let mut grouped = BTreeMap::<String, (Option<String>, Vec<String>, Vec<String>)>::new();
        for item in items {
            let path = item
                .source_refs
                .iter()
                .find(|source_ref| source_ref.role == "resource_boundary")
                .expect("boundary ref")
                .relative_ref
                .clone();
            let structural_key = item.containing_group.as_ref().map_or_else(
                || path.clone(),
                |_| path.rsplit_once('/').expect("group parent").0.to_owned(),
            );
            let entry = grouped
                .entry(structural_key)
                .or_insert_with(|| (item.containing_group.clone(), Vec::new(), Vec::new()));
            entry.1.push(item.item_id.clone());
            entry.2.push(path);
        }
        grouped
            .into_values()
            .map(
                |(containing_group, mut item_ids, mut boundary_relative_paths)| {
                    item_ids.sort();
                    boundary_relative_paths.sort();
                    ResourceIndexFactReviewUnitScope {
                        internal_group_key: resource_index_fact_review_internal_group_key(
                            containing_group.as_deref(),
                            &boundary_relative_paths,
                        )
                        .expect("group key"),
                        item_ids,
                        boundary_relative_paths,
                        containing_group,
                    }
                },
            )
            .collect()
    }

    fn source_snapshot() -> ResourceIndexSourceSnapshot {
        ResourceIndexSourceSnapshot {
            package_name: "Package".to_owned(),
            credential_revision: 1,
            folder_modified_at_unix_ms: Some(2),
            total_size_bytes: Some(3),
            captured_at_unix_ms: 5,
        }
    }

    fn package_script_facts() -> ResourceManagerPackageScriptFacts {
        ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: Some(2),
            indexed_folder_modified_at_unix_ms: Some(2),
            total_size_bytes: Some(3),
            observed_at_unix_ms: 5,
            extractor_id: "resource.test".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        }
    }

    fn package_semantics(run_id: &str) -> ResourceManagerPackageLlmSemantics {
        ResourceManagerPackageLlmSemantics {
            provenance: Some(ResourceManagerSemanticProvenance {
                run_id: run_id.to_owned(),
                producer: "resource.fact_model".to_owned(),
                model_ref: Some("ollama/model".to_owned()),
                generated_at_unix_ms: 10,
            }),
            ..Default::default()
        }
    }

    fn boundary_projection() -> ResourceBoundaryIndexProjection {
        let observed_fences = vec![ResourceBoundaryObservedFence {
            boundary_relative_path: ".".to_owned(),
            digest_sha256: "f".repeat(64),
        }];
        ResourceBoundaryIndexProjection {
            package_name: "Package".to_owned(),
            requires_review: true,
            items: Vec::new(),
            review: vec![
                BoundaryReviewEntry {
                    boundary_relative_path: "artbooks".to_owned(),
                    reason: "needs review".to_owned(),
                },
                BoundaryReviewEntry {
                    boundary_relative_path: "extras".to_owned(),
                    reason: "uncertain boundary".to_owned(),
                },
            ],
            source_fingerprint_sha256: resource_boundary_source_fingerprint_sha256(
                &observed_fences,
            )
            .expect("source fingerprint"),
            observed_fences,
            excluded_entry_count: 0,
        }
    }

    fn fact_payload(
        items: &[ResourceManagerResourceItem],
        item_id: &str,
        run_id: &str,
        source_seed: char,
        generation: u64,
        completed_at_unix_ms: u64,
    ) -> ResourceIndexPendingReviewPayload {
        let item_ids = items
            .iter()
            .map(|item| item.item_id.as_str())
            .collect::<Vec<_>>();
        let snapshot = snapshot(&item_ids, source_seed, run_id, generation);
        let scopes = review_scopes(items);
        let units = build_resource_index_fact_review_units(
            items,
            &snapshot,
            &scopes,
            run_id,
            completed_at_unix_ms,
        )
        .expect("review units");
        let unit = units
            .iter()
            .find(|unit| unit.item_ids.iter().any(|candidate| candidate == item_id))
            .expect("selected review unit");
        build_pending_fact_review_payload(
            &source_snapshot(),
            &package_script_facts(),
            &package_semantics(run_id),
            items,
            &snapshot,
            &scopes,
            unit,
        )
        .expect("pending fact payload")
    }

    fn search_diagnostics(
        payload: &ResourceIndexPendingReviewPayload,
    ) -> ResourceIndexReviewSearchDiagnostics {
        let fact = payload.as_fact().expect("fact payload");
        ResourceIndexReviewSearchDiagnostics {
            origin_run_id: fact.review_unit.origin_run_id.clone(),
            source_fingerprint_sha256: fact.review_unit.source_fingerprint_sha256.clone(),
            total_search_count: 1,
            omitted_search_count: 0,
            searches: vec![ResourceIndexReviewSearchDiagnostic {
                sequence: 1,
                target_item_id: Some(fact.review_unit.item_ids[0].clone()),
                kind: ResourceIndexReviewSearchKind::Broad,
                query_origin: ResourceIndexReviewSearchQueryOrigin::ModelPlanned,
                covered_field_ids: vec!["identity.title".to_owned()],
                query: "CPU-Z official product".to_owned(),
                provider: Some(LlmWebSearchProvider::So360Html),
                outcome: ResourceIndexReviewSearchOutcome::EvidenceFound,
                relevance_mode: ResourceIndexReviewSearchRelevanceMode::LegacyUnchecked,
                attempt_count: 1,
                last_error_code: None,
                completed_at_unix_ms: fact.review_unit.completed_at_unix_ms - 1,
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
            }],
        }
    }

    fn accepted(
        payload: &ResourceIndexPendingReviewPayload,
    ) -> ResourceIndexAcceptedFactReviewPayload {
        build_accepted_fact_review_payload(
            payload,
            payload
                .as_fact()
                .expect("fact payload")
                .fact_snapshot
                .clone(),
        )
        .expect("accepted payload")
    }

    fn replacement_payload(
        published: &ResourceIndexDocument,
        items: &[ResourceManagerResourceItem],
        item_id: &str,
        run_id: &str,
        source_seed: char,
        generation: u64,
        completed_at_unix_ms: u64,
    ) -> ResourceIndexPendingReviewPayload {
        replacement_payload_with_package_ownership(
            published,
            items,
            item_id,
            run_id,
            source_seed,
            generation,
            completed_at_unix_ms,
            false,
            &package_script_facts(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn replacement_payload_with_package_ownership(
        published: &ResourceIndexDocument,
        items: &[ResourceManagerResourceItem],
        item_id: &str,
        run_id: &str,
        source_seed: char,
        generation: u64,
        completed_at_unix_ms: u64,
        replace_package_facts: bool,
        package_facts: &ResourceManagerPackageScriptFacts,
    ) -> ResourceIndexPendingReviewPayload {
        let item_ids = items
            .iter()
            .map(|item| item.item_id.as_str())
            .collect::<Vec<_>>();
        let next_snapshot = snapshot(&item_ids, source_seed, run_id, generation);
        let scopes = review_scopes(items);
        let unit = build_resource_index_fact_review_units(
            items,
            &next_snapshot,
            &scopes,
            run_id,
            completed_at_unix_ms,
        )
        .expect("replacement review units")
        .into_iter()
        .find(|unit| unit.item_ids.iter().any(|candidate| candidate == item_id))
        .expect("replacement target");
        let current_snapshot = published
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("published snapshot");
        let fence = ResourceIndexFactReplacementFence {
            source_document_revision: published.document_revision,
            source_document_sha256: resource_index_document_canonical_sha256(published)
                .expect("source document digest"),
            source_item_ids: current_snapshot.item_ids.clone(),
            replace_package_facts,
            expected_package_facts_sha256: replace_package_facts.then(|| {
                published
                    .canonical_package_facts_sha256()
                    .expect("source package facts digest")
            }),
            target: yichen_contracts::ResourceIndexFactReplacementTarget {
                internal_group_key: unit.internal_group_key.clone(),
                item_ids: unit.item_ids.clone(),
                expected_fact_sha256: current_snapshot
                    .canonical_item_content_sha256(&unit.item_ids)
                    .expect("source target digest"),
            },
        };
        build_pending_fact_review_payload_with_intent(
            &source_snapshot(),
            package_facts,
            &package_semantics(run_id),
            items,
            &next_snapshot,
            &scopes,
            &unit,
            replace_package_facts,
            ResourceIndexFactPublicationIntent::ReplaceExisting(fence),
        )
        .expect("replacement pending payload")
    }

    fn unresolved_fact_payload() -> ResourceIndexPendingReviewPayload {
        let mut payload = fact_payload(
            &[item("item-1", None)],
            "item-1",
            "origin-run-1",
            'a',
            1,
            20,
        );
        let fact = match &mut payload.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        fact.fact_snapshot.generated_values[0].value.status =
            ResourceIndexFieldValueStatus::Unknown;
        fact.fact_snapshot.generated_values[0].value.values.clear();
        fact.review_unit.unit_fact_sha256 =
            resource_index_fact_review_unit_sha256(&fact.fact_snapshot, &fact.review_unit.item_ids)
                .expect("unit digest");
        fact.facts_receipt.fact_snapshot_sha256 = fact
            .fact_snapshot
            .canonical_sha256()
            .expect("snapshot digest");
        payload.validate().expect("unresolved pending payload");
        payload
    }

    fn refilled_payload(
        current: &ResourceIndexPendingReviewPayload,
        refill_run_id: &str,
    ) -> ResourceIndexPendingReviewPayload {
        let mut replacement = current.clone();
        let current_sha256 = current.canonical_sha256().expect("current digest");
        let fact = match &mut replacement.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        let completed_at_unix_ms = 30;
        let generated = &mut fact.fact_snapshot.generated_values[0];
        generated.value.status = ResourceIndexFieldValueStatus::Known;
        generated.value.values = vec![json!("Refilled title")];
        generated.provenance = ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_refill".to_owned(),
            run_id: Some(refill_run_id.to_owned()),
            model_ref: Some("ollama/model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: completed_at_unix_ms,
        };
        fact.fact_snapshot.revision += 1;
        fact.fact_snapshot.generation += 1;
        fact.fact_snapshot.captured_at_unix_ms = completed_at_unix_ms;
        fact.review_unit.fact_generation = fact.fact_snapshot.generation;
        fact.review_unit.completed_at_unix_ms = completed_at_unix_ms;
        fact.review_unit.unit_fact_sha256 =
            resource_index_fact_review_unit_sha256(&fact.fact_snapshot, &fact.review_unit.item_ids)
                .expect("unit digest");
        fact.facts_receipt.fact_snapshot_revision = fact.fact_snapshot.revision;
        fact.facts_receipt.fact_snapshot_sha256 = fact
            .fact_snapshot
            .canonical_sha256()
            .expect("snapshot digest");
        fact.facts_receipt.completed_at_unix_ms = completed_at_unix_ms;
        fact.refill_history
            .push(ResourceIndexReviewRefillAuditEntry {
                refill_run_id: refill_run_id.to_owned(),
                unit_id: fact.review_unit.unit_id.clone(),
                origin_run_id: fact.review_unit.origin_run_id.clone(),
                input_payload_sha256: current_sha256,
                source_fingerprint_sha256: fact.review_unit.source_fingerprint_sha256.clone(),
                item_ids: fact.review_unit.item_ids.clone(),
                targets: vec![ResourceIndexReviewRefillTarget::Field {
                    item_id: Some("item-1".to_owned()),
                    field_id: "identity.title".to_owned(),
                }],
                completed_at_unix_ms,
            });
        let projected = project_resource_index_pending_fact_refill_draft(current, &replacement)
            .expect("project refill draft");
        match &mut replacement.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact.review_draft = projected,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        }
        replacement.validate().expect("valid refill payload");
        replacement
    }

    fn with_cleared_field_draft(
        mut payload: ResourceIndexPendingReviewPayload,
    ) -> ResourceIndexPendingReviewPayload {
        let automatic_sha256 =
            resource_index_pending_fact_automatic_sha256(&payload).expect("automatic digest");
        let fact = match &mut payload.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        fact.review_draft = Some(ResourceIndexReviewFactDraft {
            entry_id: "entry-1".to_owned(),
            unit_id: fact.review_unit.unit_id.clone(),
            base_automatic_payload_sha256: automatic_sha256,
            item_ids: fact.review_unit.item_ids.clone(),
            decision: ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
            cleared_field_keys: vec![ResourceIndexFactKey {
                item_id: Some("item-1".to_owned()),
                field_id: "identity.title".to_owned(),
            }],
            cleared_classification_item_ids: Vec::new(),
            review_acknowledgements: None,
            updated_at_unix_ms: 25,
        });
        payload.validate().expect("valid cleared draft");
        payload
    }

    fn with_review_acknowledgements(
        mut payload: ResourceIndexPendingReviewPayload,
        review_acknowledgements: ResourceIndexReviewFactAcknowledgements,
    ) -> ResourceIndexPendingReviewPayload {
        let automatic_sha256 =
            resource_index_pending_fact_automatic_sha256(&payload).expect("automatic digest");
        let fact = match &mut payload.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        fact.review_draft = Some(ResourceIndexReviewFactDraft {
            entry_id: "entry-1".to_owned(),
            unit_id: fact.review_unit.unit_id.clone(),
            base_automatic_payload_sha256: automatic_sha256,
            item_ids: fact.review_unit.item_ids.clone(),
            decision: ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
            cleared_field_keys: Vec::new(),
            cleared_classification_item_ids: Vec::new(),
            review_acknowledgements: Some(review_acknowledgements),
            updated_at_unix_ms: fact.review_unit.completed_at_unix_ms + 1,
        });
        payload
    }

    #[test]
    fn row_acknowledgements_must_name_complete_standalone_rows() {
        let complete = with_review_acknowledgements(
            fact_payload(
                &[item("item-1", None)],
                "item-1",
                "origin-run-1",
                'a',
                1,
                20,
            ),
            ResourceIndexReviewFactAcknowledgements {
                confirmed_standalone_item_ids: vec!["item-1".to_owned()],
                package_facts_confirmed: false,
            },
        );
        complete
            .validate()
            .expect("complete standalone acknowledgement");

        let mut cleared_black_field = complete.clone();
        let cleared_fact = match &mut cleared_black_field.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        cleared_fact
            .review_draft
            .as_mut()
            .expect("review draft")
            .cleared_field_keys
            .push(ResourceIndexFactKey {
                item_id: Some("item-1".to_owned()),
                field_id: "identity.title".to_owned(),
            });
        assert_eq!(
            cleared_black_field
                .validate()
                .expect_err("cleared black field cannot remain acknowledged"),
            error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload)
        );

        let incomplete = with_review_acknowledgements(
            unresolved_fact_payload(),
            ResourceIndexReviewFactAcknowledgements {
                confirmed_standalone_item_ids: vec!["item-1".to_owned()],
                package_facts_confirmed: false,
            },
        );
        assert_eq!(
            incomplete
                .validate()
                .expect_err("red standalone row cannot be acknowledged"),
            error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload)
        );

        let mut corrected = with_review_acknowledgements(
            unresolved_fact_payload(),
            ResourceIndexReviewFactAcknowledgements {
                confirmed_standalone_item_ids: vec!["item-1".to_owned()],
                package_facts_confirmed: false,
            },
        );
        let corrected_fact = match &mut corrected.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        corrected_fact
            .review_draft
            .as_mut()
            .expect("review draft")
            .decision
            .field_overrides
            .push(yichen_contracts::ResourceIndexFactOverridePatch {
                item_id: Some("item-1".to_owned()),
                field_id: "identity.title".to_owned(),
                replacement: Some(ResourceIndexFieldValue {
                    field_id: "identity.title".to_owned(),
                    status: ResourceIndexFieldValueStatus::Known,
                    values: vec![json!("Human title")],
                    evidence_urls: Vec::new(),
                }),
                provenance: ResourceIndexFactProvenance {
                    kind: ResourceIndexFactProvenanceKind::HumanOverride,
                    producer_id: "resource.fact_review.human".to_owned(),
                    run_id: None,
                    model_ref: None,
                    source_urls: Vec::new(),
                    recorded_at_unix_ms: 21,
                },
            });
        corrected
            .validate()
            .expect("manual correction makes standalone acknowledgement complete");

        let grouped = with_review_acknowledgements(
            fact_payload(
                &[
                    item("item-1", Some("artbooks")),
                    item("item-2", Some("artbooks")),
                ],
                "item-1",
                "origin-run-group",
                'b',
                1,
                20,
            ),
            ResourceIndexReviewFactAcknowledgements {
                confirmed_standalone_item_ids: vec!["item-1".to_owned()],
                package_facts_confirmed: false,
            },
        );
        assert_eq!(
            grouped
                .validate()
                .expect_err("one member of an atomic containing group cannot be acknowledged"),
            error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload)
        );
    }

    #[test]
    fn package_acknowledgement_requires_a_complete_package_model_row() {
        let mut automatic = fact_payload(
            &[item("item-1", None)],
            "item-1",
            "origin-run-1",
            'a',
            1,
            20,
        );
        let fact = match &mut automatic.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        let mut package_value = fact.fact_snapshot.generated_values[0].clone();
        package_value.item_id = None;
        package_value.value.field_id = "package.publisher".to_owned();
        package_value.value.values = vec![json!("Publisher")];
        fact.fact_snapshot
            .required_facts
            .push(ResourceIndexFactKey {
                item_id: None,
                field_id: "package.publisher".to_owned(),
            });
        fact.fact_snapshot.required_facts.sort();
        fact.fact_snapshot.generated_values.push(package_value);
        fact.fact_snapshot.generated_values.sort_by(|left, right| {
            (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
        });
        fact.review_unit.unit_fact_sha256 =
            resource_index_fact_review_unit_sha256(&fact.fact_snapshot, &fact.review_unit.item_ids)
                .expect("unit digest");
        fact.facts_receipt.fact_snapshot_sha256 = fact
            .fact_snapshot
            .canonical_sha256()
            .expect("snapshot digest");

        let acknowledged = with_review_acknowledgements(
            automatic.clone(),
            ResourceIndexReviewFactAcknowledgements {
                confirmed_standalone_item_ids: Vec::new(),
                package_facts_confirmed: true,
            },
        );
        acknowledged
            .validate()
            .expect("complete package row acknowledgement");

        let incomplete_fact = match &mut automatic.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        let package_value = incomplete_fact
            .fact_snapshot
            .generated_values
            .iter_mut()
            .find(|value| value.item_id.is_none())
            .expect("package value");
        package_value.value.status = ResourceIndexFieldValueStatus::Unknown;
        package_value.value.values.clear();
        incomplete_fact.review_unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(
            &incomplete_fact.fact_snapshot,
            &incomplete_fact.review_unit.item_ids,
        )
        .expect("unit digest");
        incomplete_fact.facts_receipt.fact_snapshot_sha256 = incomplete_fact
            .fact_snapshot
            .canonical_sha256()
            .expect("snapshot digest");
        let incomplete = with_review_acknowledgements(
            automatic,
            ResourceIndexReviewFactAcknowledgements {
                confirmed_standalone_item_ids: Vec::new(),
                package_facts_confirmed: true,
            },
        );
        assert_eq!(
            incomplete
                .validate()
                .expect_err("red package row cannot be acknowledged"),
            error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload)
        );
    }

    #[test]
    fn draft_tombstone_is_durable_outside_the_automatic_base_and_blocks_publish() {
        let automatic = fact_payload(
            &[item("item-1", None)],
            "item-1",
            "origin-run-1",
            'a',
            1,
            20,
        );
        let automatic_sha256 =
            resource_index_pending_fact_automatic_sha256(&automatic).expect("automatic digest");
        let drafted = with_cleared_field_draft(automatic);
        assert_eq!(
            resource_index_pending_fact_automatic_sha256(&drafted)
                .expect("draft-independent digest"),
            automatic_sha256
        );
        assert_ne!(
            drafted.canonical_sha256().expect("full digest"),
            automatic_sha256
        );
        assert!(
            build_accepted_fact_review_payload(
                &drafted,
                drafted.as_fact().expect("fact").fact_snapshot.clone(),
            )
            .is_err(),
            "a cleared red field must not publish by revealing generated"
        );

        let refilled = refilled_payload(&drafted, "refill-run-1");
        assert!(
            refilled.as_fact().expect("fact").review_draft.is_none(),
            "a successful refill removes its cleared tombstone"
        );
        validate_resource_index_pending_fact_refill_transition(&drafted, &refilled)
            .expect("cleared slot may be refilled");
    }

    #[test]
    fn refill_transition_binds_new_model_run_to_old_payload_digest() {
        let current = unresolved_fact_payload();
        let replacement = refilled_payload(&current, "refill-run-1");
        validate_resource_index_pending_fact_refill_transition(&current, &replacement)
            .expect("genuine refill lineage");

        let mut forged_origin = replacement.clone();
        match &mut forged_origin.body {
            ResourceIndexPendingReviewBody::Fact(fact) => {
                fact.fact_snapshot.generated_values[0].provenance.run_id =
                    Some("origin-run-1".to_owned());
            }
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        }
        assert_eq!(
            validate_resource_index_pending_fact_refill_transition(&current, &forged_origin)
                .expect_err("refill cannot impersonate origin"),
            error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition)
        );

        let mut stale = replacement;
        match &mut stale.body {
            ResourceIndexPendingReviewBody::Fact(fact) => {
                fact.refill_history[0].input_payload_sha256 = "f".repeat(64);
            }
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        }
        assert_eq!(
            validate_resource_index_pending_fact_refill_transition(&current, &stale)
                .expect_err("old digest CAS is mandatory"),
            error(ResourceIndexPendingReviewErrorKind::InvalidRefillTransition)
        );
    }

    #[test]
    fn fact_payload_is_tagged_unit_scoped_and_digest_stable() {
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
            item("item-3", None),
        ];
        let payload = fact_payload(&items, "item-1", "run-1", 'a', 1, 20);
        payload.validate().expect("valid pending fact payload");
        let fact = payload.as_fact().expect("fact body");

        assert_eq!(fact.review_unit.item_ids, ["item-1", "item-2"]);
        assert_eq!(fact.fact_snapshot.item_ids, fact.review_unit.item_ids);
        assert_eq!(fact.items.len(), 2);
        assert_eq!(
            payload.canonical_sha256().expect("canonical digest"),
            payload.clone().canonical_sha256().expect("clone digest")
        );
        let encoded = serde_json::to_value(&payload).expect("tagged JSON");
        assert_eq!(encoded["body"]["kind"], "fact");

        let mut stale = payload.clone();
        let stale_fact = match &mut stale.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        stale_fact.review_unit.unit_fact_sha256 = "b".repeat(64);
        assert!(stale.validate().is_err());

        let mut wrong_run = payload;
        let wrong_run_fact = match &mut wrong_run.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        wrong_run_fact.facts_receipt.run_id = "run-other".to_owned();
        assert!(wrong_run.validate().is_err());
    }

    #[test]
    fn absent_search_diagnostics_preserve_historical_json_and_digest() {
        let payload = fact_payload(&[item("item-1", None)], "item-1", "run-1", 'a', 1, 20);
        let historical_json = serde_json::to_vec(&payload).expect("historical JSON");
        assert!(
            !String::from_utf8_lossy(&historical_json).contains("search_diagnostics"),
            "optional diagnostics must remain absent from old v1 JSON"
        );
        let historical_sha256 = payload.canonical_sha256().expect("historical digest");

        let decoded: ResourceIndexPendingReviewPayload =
            serde_json::from_slice(&historical_json).expect("old v1 JSON remains readable");
        assert_eq!(
            serde_json::to_vec(&decoded).expect("stable re-encoding"),
            historical_json
        );
        assert_eq!(
            decoded.canonical_sha256().expect("decoded digest"),
            historical_sha256
        );
        assert!(
            decoded
                .as_fact()
                .expect("fact payload")
                .search_diagnostics
                .is_none()
        );
    }

    #[test]
    fn search_diagnostics_attach_once_bind_to_the_fact_unit_and_survive_refill() {
        let current = unresolved_fact_payload();
        let diagnostics = search_diagnostics(&current);
        let original_sha256 = current.canonical_sha256().expect("original digest");
        let attached =
            attach_resource_index_pending_fact_search_diagnostics(current, diagnostics.clone())
                .expect("bound diagnostics");
        attached.validate().expect("diagnostic payload validates");
        assert_ne!(
            attached.canonical_sha256().expect("diagnostic digest"),
            original_sha256
        );
        assert_eq!(
            resource_index_pending_fact_automatic_sha256(&attached)
                .expect("automatic diagnostic digest"),
            attached
                .canonical_sha256()
                .expect("pending diagnostic digest"),
            "the immutable diagnostic is part of the automatic review base"
        );
        assert_eq!(
            attached
                .as_fact()
                .expect("fact")
                .search_diagnostics
                .as_ref(),
            Some(&diagnostics)
        );
        assert!(
            attach_resource_index_pending_fact_search_diagnostics(
                attached.clone(),
                diagnostics.clone()
            )
            .is_err(),
            "immutable diagnostics cannot be replaced"
        );

        let refilled = refilled_payload(&attached, "refill-run-1");
        validate_resource_index_pending_fact_refill_transition(&attached, &refilled)
            .expect("refill preserves the original search audit");
        assert_eq!(
            refilled
                .as_fact()
                .expect("refilled fact")
                .search_diagnostics
                .as_ref(),
            Some(&diagnostics)
        );

        let base = fact_payload(&[item("item-1", None)], "item-1", "run-1", 'a', 1, 20);
        let mut invalid_bindings = Vec::new();
        let mut wrong_run = search_diagnostics(&base);
        wrong_run.origin_run_id = "run-other".to_owned();
        invalid_bindings.push(wrong_run);
        let mut wrong_source = search_diagnostics(&base);
        wrong_source.source_fingerprint_sha256 = "b".repeat(64);
        invalid_bindings.push(wrong_source);
        let mut wrong_item = search_diagnostics(&base);
        wrong_item.searches[0].target_item_id = Some("item-other".to_owned());
        invalid_bindings.push(wrong_item);
        let mut wrong_field = search_diagnostics(&base);
        wrong_field.searches[0].covered_field_ids = vec!["identity.publisher".to_owned()];
        invalid_bindings.push(wrong_field);
        let mut future_search = search_diagnostics(&base);
        future_search.searches[0].completed_at_unix_ms = 21;
        invalid_bindings.push(future_search);

        for invalid_diagnostics in invalid_bindings {
            assert_eq!(
                attach_resource_index_pending_fact_search_diagnostics(
                    base.clone(),
                    invalid_diagnostics
                )
                .expect_err("diagnostics cannot escape their completed unit"),
                error(ResourceIndexPendingReviewErrorKind::InvalidFactPayload)
            );
        }
    }

    #[test]
    fn fact_builder_rejects_half_of_a_containing_group() {
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
        ];
        let snapshot = snapshot(&["item-1", "item-2"], 'a', "run-1", 1);
        let scopes = review_scopes(&items);
        let mut unit =
            build_resource_index_fact_review_units(&items, &snapshot, &scopes, "run-1", 20)
                .expect("complete group")
                .remove(0);
        unit.item_ids.pop();
        unit.unit_id = resource_index_fact_review_unit_id(
            &unit.origin_run_id,
            &snapshot.source_fingerprint_sha256,
            &unit.item_ids,
        )
        .expect("partial ID");
        unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(&snapshot, &unit.item_ids)
            .expect("partial digest");

        assert!(
            build_pending_fact_review_payload(
                &source_snapshot(),
                &package_script_facts(),
                &package_semantics("run-1"),
                &items,
                &snapshot,
                &scopes,
                &unit,
            )
            .is_err()
        );
    }

    #[test]
    fn boundary_payload_binds_the_complete_projection_and_derived_reviews() {
        let payload = build_pending_boundary_review_payload(
            &source_snapshot(),
            "run-boundary",
            boundary_projection(),
            20,
        )
        .expect("boundary payload");
        payload.validate().expect("valid boundary payload");
        let boundary = match &payload.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => unreachable!(),
        };
        assert_eq!(boundary.review_entries.len(), 2);
        assert_eq!(boundary.projection.review.len(), 2);
        assert_eq!(
            boundary.projection.source_fingerprint_sha256,
            resource_boundary_source_fingerprint_sha256(&boundary.projection.observed_fences)
                .expect("derived fingerprint")
        );
        assert_eq!(
            payload.canonical_sha256().expect("canonical payload"),
            payload.clone().canonical_sha256().expect("clone payload")
        );

        let mut changed_projection = payload.clone();
        let boundary = match &mut changed_projection.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => unreachable!(),
        };
        boundary.projection.review[0].reason = "changed projection".to_owned();
        assert!(changed_projection.validate().is_err());

        let mut changed_review = payload.clone();
        let boundary = match &mut changed_review.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => unreachable!(),
        };
        boundary.review_entries[0].reason = "changed".to_owned();
        assert!(changed_review.validate().is_err());

        let mut changed_fence = payload;
        let boundary = match &mut changed_fence.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => unreachable!(),
        };
        boundary.projection.observed_fences[0].digest_sha256 = "e".repeat(64);
        assert!(changed_fence.validate().is_err());
    }

    #[test]
    fn boundary_partial_draft_is_bound_to_the_automatic_payload_and_review_entry() {
        let mut payload = build_pending_boundary_review_payload(
            &source_snapshot(),
            "run-boundary",
            boundary_projection(),
            20,
        )
        .expect("boundary payload");
        let automatic_sha256 =
            resource_index_pending_boundary_automatic_sha256(&payload).expect("automatic digest");
        let boundary = match &mut payload.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => unreachable!(),
        };
        let review = boundary.review_entries[0].clone();
        boundary.review_draft = Some(ResourceIndexReviewBoundaryDraft {
            entry_id: "entry-1".to_owned(),
            unit_id: "unit-1".to_owned(),
            base_automatic_payload_sha256: automatic_sha256.clone(),
            decision: yichen_contracts::ResourceIndexReviewBoundaryDecision {
                resolve_boundaries: vec![yichen_contracts::ResourceIndexBoundaryResolutionPatch {
                    review_id: review.review_id.clone(),
                    boundary_relative_path: review.boundary_relative_path.clone(),
                    resolution: yichen_contracts::ResourceIndexBoundaryResolution::KeepAsItem,
                }],
                expand_directories: Vec::new(),
                reject_item_ids: Vec::new(),
                merge_containing_groups: Vec::new(),
            },
            updated_at_unix_ms: 25,
        });
        payload.validate().expect("valid partial boundary draft");
        assert_eq!(
            resource_index_pending_boundary_automatic_sha256(&payload)
                .expect("draft-independent automatic digest"),
            automatic_sha256
        );

        let mut forged = payload;
        let boundary = match &mut forged.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => unreachable!(),
        };
        boundary
            .review_draft
            .as_mut()
            .expect("draft")
            .decision
            .resolve_boundaries[0]
            .review_id = "review-forged".to_owned();
        assert_eq!(
            forged
                .validate()
                .expect_err("draft cannot claim a foreign review entry"),
            error(ResourceIndexPendingReviewErrorKind::InvalidBoundaryPayload)
        );
    }

    #[test]
    fn first_accepted_unit_creates_a_reviewed_only_document() {
        let items = vec![item("item-1", None)];
        let pending = fact_payload(&items, "item-1", "run-1", 'a', 1, 20);
        let accepted = accepted(&pending);

        let published = publish_reviewed_fact_payloads(
            None,
            std::slice::from_ref(&accepted),
            "publish-run-1",
            20,
        )
        .expect("first reviewed publication");
        published.validate().expect("valid first YCR");
        let snapshot = published
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("published snapshot");
        assert!(!snapshot.requires_review);
        assert!(snapshot.is_review_complete());
        assert_eq!(published.index_stage.review_units.len(), 1);
        assert_eq!(
            published.index_stage.review_units[0].status,
            ResourceIndexFactReviewUnitStatus::Reviewed
        );
        assert_eq!(
            published.index_stage.review_units[0].reviewed_at_unix_ms,
            Some(20)
        );
    }

    #[test]
    fn accepted_units_append_and_exact_replay_is_a_no_op() {
        let items = vec![item("item-1", None), item("item-2", None)];
        let first = fact_payload(&items, "item-1", "run-1", 'a', 1, 20);
        let second = fact_payload(&items, "item-2", "run-2", 'a', 1, 30);
        let first = accepted(&first);
        let second = accepted(&second);
        let published = publish_reviewed_fact_payloads(None, &[first], "publish-run-1", 20)
            .expect("first publication");
        let appended = publish_reviewed_fact_payloads(
            Some(&published),
            std::slice::from_ref(&second),
            "publish-run-2",
            30,
        )
        .expect("appended publication");
        appended.validate().expect("valid appended YCR");
        assert_eq!(appended.items.len(), 2);
        assert_eq!(appended.index_stage.review_units.len(), 2);
        assert_eq!(
            appended
                .index_stage
                .fact_snapshot
                .as_ref()
                .expect("appended snapshot")
                .item_ids,
            ["item-1", "item-2"]
        );

        let replayed =
            publish_reviewed_fact_payloads(Some(&appended), &[second], "publish-run-replay", 40)
                .expect("idempotent replay");
        assert_eq!(replayed, appended);
    }

    #[test]
    fn explicit_reindex_replaces_one_item_and_preserves_its_sibling() {
        let items = vec![item("item-1", None), item("item-2", None)];
        let first = accepted(&fact_payload(&items, "item-1", "run-1", 'a', 1, 20));
        let second = accepted(&fact_payload(&items, "item-2", "run-2", 'a', 1, 20));
        let published = publish_reviewed_fact_payloads(None, &[first, second], "publish-base", 20)
            .expect("base reviewed document");
        let replacement = replacement_payload(&published, &items, "item-1", "rerun-1", 'b', 2, 30);
        let mut reviewed = replacement
            .as_fact()
            .expect("replacement fact")
            .fact_snapshot
            .clone();
        reviewed.revision = 2;
        reviewed
            .human_overrides
            .push(ResourceIndexHumanFactOverride {
                item_id: Some("item-1".to_owned()),
                value: ResourceIndexFieldValue {
                    field_id: "identity.title".to_owned(),
                    status: ResourceIndexFieldValueStatus::Known,
                    values: vec![json!("Reviewed replacement")],
                    evidence_urls: Vec::new(),
                },
                provenance: ResourceIndexFactProvenance {
                    kind: ResourceIndexFactProvenanceKind::HumanOverride,
                    producer_id: "resource.review_table".to_owned(),
                    run_id: Some("rerun-1".to_owned()),
                    model_ref: None,
                    source_urls: Vec::new(),
                    recorded_at_unix_ms: 30,
                },
            });
        let accepted_replacement =
            build_accepted_fact_review_payload(&replacement, reviewed).expect("accepted rerun");

        let replaced = publish_reviewed_fact_payloads(
            Some(&published),
            std::slice::from_ref(&accepted_replacement),
            "publish-rerun",
            30,
        )
        .expect("item replacement");
        replaced.validate().expect("valid replacement document");
        let snapshot = replaced
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("replacement snapshot");
        assert_eq!(snapshot.item_ids, ["item-1", "item-2"]);
        assert_eq!(snapshot.source_fingerprint_sha256, "b".repeat(64));
        assert!(snapshot.human_overrides.iter().any(|value| {
            value.item_id.as_deref() == Some("item-1")
                && value.value.values == [json!("Reviewed replacement")]
        }));
        assert!(snapshot.generated_values.iter().any(|value| {
            value.item_id.as_deref() == Some("item-2")
                && value.value.values == [json!("Title item-2")]
        }));
        assert_eq!(replaced.index_stage.review_units.len(), 2);
        assert!(
            replaced
                .index_stage
                .review_units
                .iter()
                .any(|unit| { unit.item_ids == ["item-1"] && unit.origin_run_id == "rerun-1" })
        );
        assert!(
            replaced
                .index_stage
                .review_units
                .iter()
                .any(|unit| { unit.item_ids == ["item-2"] && unit.origin_run_id == "run-2" })
        );

        let replayed = publish_reviewed_fact_payloads(
            Some(&replaced),
            std::slice::from_ref(&accepted_replacement),
            "publish-rerun",
            31,
        )
        .expect("same-token crash replay");
        assert_eq!(replayed, replaced);
        let stale = publish_reviewed_fact_payloads(
            Some(&replaced),
            &[accepted_replacement],
            "publish-unrelated",
            32,
        )
        .expect_err("stale replacement fence must fail");
        assert_eq!(
            stale.kind(),
            ResourceIndexPendingReviewErrorKind::MergeConflict
        );
    }

    #[test]
    fn only_whole_package_rerun_replaces_package_facts_with_a_digest_cas() {
        let items = vec![item("item-1", None), item("item-2", None)];
        let first = accepted(&fact_payload(&items, "item-1", "run-1", 'a', 1, 20));
        let second = accepted(&fact_payload(&items, "item-2", "run-2", 'a', 1, 20));
        let published = publish_reviewed_fact_payloads(None, &[first, second], "publish-base", 20)
            .expect("base reviewed document");
        let original_package_facts = published.package_script_facts.clone();
        let original_package_semantics = published.package_semantics.clone();
        let mut refreshed_package_facts = original_package_facts.clone();
        refreshed_package_facts.extractor_version = "2".to_owned();
        refreshed_package_facts.observed_at_unix_ms = 6;

        let partial = replacement_payload_with_package_ownership(
            &published,
            &items,
            "item-1",
            "rerun-partial",
            'b',
            2,
            30,
            false,
            &refreshed_package_facts,
        );
        let partial_published = publish_reviewed_fact_payloads(
            Some(&published),
            &[accepted(&partial)],
            "publish-partial",
            30,
        )
        .expect("partial replacement");
        assert_eq!(
            partial_published.package_script_facts, original_package_facts,
            "item-scoped reruns retain package facts"
        );
        assert_eq!(
            partial_published.package_semantics, original_package_semantics,
            "item-scoped reruns retain package semantics"
        );

        let whole_owner = replacement_payload_with_package_ownership(
            &published,
            &items,
            "item-1",
            "rerun-whole-owner",
            'b',
            2,
            30,
            true,
            &refreshed_package_facts,
        );
        let whole_published = publish_reviewed_fact_payloads(
            Some(&published),
            &[accepted(&whole_owner)],
            "publish-whole-owner",
            30,
        )
        .expect("whole-package owner replacement");
        assert_eq!(
            whole_published.package_script_facts, refreshed_package_facts,
            "the single package owner replaces package facts"
        );
        assert_ne!(
            whole_published.package_semantics, original_package_semantics,
            "the single package owner replaces package semantics"
        );
        let whole_snapshot = whole_published
            .index_stage
            .fact_snapshot
            .as_ref()
            .expect("whole-package snapshot");
        let package_value_count = whole_snapshot
            .script_values
            .iter()
            .filter(|value| value.item_id.is_none())
            .count();
        assert_eq!(
            package_value_count, 1,
            "old package-level values are removed before the new owner is appended"
        );

        let mut concurrent_package_change = published.clone();
        concurrent_package_change.document_revision += 1;
        let (snapshot_revision, snapshot_sha256) = {
            let snapshot = concurrent_package_change
                .index_stage
                .fact_snapshot
                .as_mut()
                .expect("concurrent package snapshot");
            snapshot.revision += 1;
            snapshot.required_facts.push(ResourceIndexFactKey {
                item_id: None,
                field_id: "package.summary".to_owned(),
            });
            snapshot.required_facts.sort();
            snapshot
                .generated_values
                .push(ResourceIndexGeneratedFactValue {
                    item_id: None,
                    value: ResourceIndexFieldValue {
                        field_id: "package.summary".to_owned(),
                        status: ResourceIndexFieldValueStatus::Known,
                        values: vec![json!("Automatic summary")],
                        evidence_urls: Vec::new(),
                    },
                    provenance: provenance("run-1"),
                });
            snapshot.generated_values.sort_by(|left, right| {
                (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
            });
            snapshot
                .human_overrides
                .push(ResourceIndexHumanFactOverride {
                    item_id: None,
                    value: ResourceIndexFieldValue {
                        field_id: "package.summary".to_owned(),
                        status: ResourceIndexFieldValueStatus::Known,
                        values: vec![json!("Reviewed summary")],
                        evidence_urls: Vec::new(),
                    },
                    provenance: ResourceIndexFactProvenance {
                        kind: ResourceIndexFactProvenanceKind::HumanOverride,
                        producer_id: "resource.review_table".to_owned(),
                        run_id: Some("concurrent-review".to_owned()),
                        model_ref: None,
                        source_urls: Vec::new(),
                        recorded_at_unix_ms: 20,
                    },
                });
            (
                snapshot.revision,
                snapshot
                    .canonical_sha256()
                    .expect("concurrent snapshot digest"),
            )
        };
        let facts_receipt = concurrent_package_change
            .index_stage
            .receipts
            .facts
            .as_mut()
            .expect("concurrent facts receipt");
        facts_receipt.fact_snapshot_revision = snapshot_revision;
        facts_receipt.fact_snapshot_sha256 = snapshot_sha256;
        concurrent_package_change
            .validate()
            .expect("concurrent package fact publication");
        assert_eq!(
            publish_reviewed_fact_payloads(
                Some(&concurrent_package_change),
                &[accepted(&whole_owner)],
                "publish-stale-owner",
                31,
            )
            .expect_err("package fact CAS drift")
            .kind(),
            ResourceIndexPendingReviewErrorKind::MergeConflict
        );
    }

    #[test]
    fn replacement_intent_rejects_half_of_a_containing_group() {
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
        ];
        let base = accepted(&fact_payload(&items, "item-1", "run-base", 'a', 1, 20));
        let published =
            publish_reviewed_fact_payloads(None, &[base], "publish-base", 20).expect("base group");
        let mut replacement =
            replacement_payload(&published, &items, "item-1", "rerun-group", 'b', 2, 30);
        let fact = match &mut replacement.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        let ResourceIndexFactPublicationIntent::ReplaceExisting(fence) =
            &mut fact.publication_intent
        else {
            unreachable!()
        };
        fence.target.item_ids.pop();
        assert!(replacement.validate().is_err());
    }

    #[test]
    fn replacement_targets_from_one_batch_publish_sequentially() {
        let items = vec![item("item-1", None), item("item-2", None)];
        let first = accepted(&fact_payload(&items, "item-1", "run-1", 'a', 1, 20));
        let second = accepted(&fact_payload(&items, "item-2", "run-2", 'a', 1, 20));
        let published = publish_reviewed_fact_payloads(None, &[first, second], "publish-base", 20)
            .expect("base reviewed document");
        let first_replacement =
            replacement_payload(&published, &items, "item-1", "rerun-1", 'b', 2, 30);
        let second_replacement =
            replacement_payload(&published, &items, "item-2", "rerun-2", 'b', 2, 30);

        let after_first = publish_reviewed_fact_payloads(
            Some(&published),
            &[accepted(&first_replacement)],
            "publish-rerun-1",
            30,
        )
        .expect("first target");
        let after_second = publish_reviewed_fact_payloads(
            Some(&after_first),
            &[accepted(&second_replacement)],
            "publish-rerun-2",
            31,
        )
        .expect("second target after global snapshot advance");
        after_second.validate().expect("valid sequential result");
        assert_eq!(after_second.items.len(), 2);
        assert_eq!(after_second.index_stage.review_units.len(), 2);
        assert!(
            after_second
                .index_stage
                .review_units
                .iter()
                .any(|unit| { unit.item_ids == ["item-1"] && unit.origin_run_id == "rerun-1" })
        );
        assert!(
            after_second
                .index_stage
                .review_units
                .iter()
                .any(|unit| { unit.item_ids == ["item-2"] && unit.origin_run_id == "rerun-2" })
        );
    }

    #[test]
    fn explicit_reindex_migrates_legacy_document_without_losing_siblings() {
        let items = vec![item("item-1", None), item("item-2", None)];
        let first = accepted(&fact_payload(&items, "item-1", "run-1", 'a', 1, 20));
        let second = accepted(&fact_payload(&items, "item-2", "run-2", 'a', 1, 20));
        let modern = publish_reviewed_fact_payloads(None, &[first, second], "legacy-source", 20)
            .expect("modern fixture source");
        let legacy_bytes = serde_json::to_vec(&json!({
            "schema_id": modern.schema_id,
            "schema_version": yichen_contracts::RESOURCE_INDEX_DOCUMENT_LEGACY_SCHEMA_VERSION,
            "document_revision": modern.document_revision,
            "source_snapshot": modern.source_snapshot,
            "package_script_facts": modern.package_script_facts,
            "package_semantics": modern.package_semantics,
            "items": modern.items,
            "artifact_refs": modern.artifact_refs,
            "provenance": modern.provenance,
        }))
        .expect("legacy bytes");
        let legacy =
            crate::decode_resource_index_document(&legacy_bytes).expect("migrated legacy document");
        assert!(legacy.index_stage.execution_mode.is_legacy_compatibility());

        let replacement =
            replacement_payload(&legacy, &items, "item-1", "rerun-legacy", 'b', 2, 30);
        let migrated = publish_reviewed_fact_payloads(
            Some(&legacy),
            &[accepted(&replacement)],
            "publish-legacy-rerun",
            30,
        )
        .expect("legacy item replacement");
        migrated
            .validate()
            .expect("valid migrated reviewed document");
        assert_eq!(migrated.items.len(), 2);
        assert_eq!(
            migrated.index_stage.execution_mode,
            ResourceIndexStageExecutionMode::Automatic
        );
        assert_eq!(migrated.index_stage.review_units.len(), 2);
        assert!(migrated.index_stage.review_units.iter().all(|unit| {
            unit.status == ResourceIndexFactReviewUnitStatus::Reviewed
                && unit.reviewed_at_unix_ms.is_some()
        }));
        assert!(
            migrated
                .index_stage
                .fact_snapshot
                .as_ref()
                .expect("migrated snapshot")
                .generated_values
                .iter()
                .any(|value| {
                    value.item_id.as_deref() == Some("item-2")
                        && value.provenance.kind == ResourceIndexFactProvenanceKind::LegacyImport
                })
        );
    }

    #[test]
    fn one_containing_group_publishes_as_one_atomic_reviewed_unit() {
        let items = vec![
            item("item-1", Some("artbooks")),
            item("item-2", Some("artbooks")),
        ];
        let pending = fact_payload(&items, "item-1", "run-1", 'a', 1, 20);
        let published =
            publish_reviewed_fact_payloads(None, &[accepted(&pending)], "publish-run-1", 20)
                .expect("group publication");

        assert_eq!(published.items.len(), 2);
        assert_eq!(published.index_stage.review_units.len(), 1);
        assert_eq!(
            published.index_stage.review_units[0].item_ids,
            ["item-1", "item-2"]
        );
        assert_eq!(
            published.index_stage.review_units[0]
                .containing_group
                .as_deref(),
            Some("artbooks")
        );
    }

    #[test]
    fn same_unit_with_a_different_reviewed_digest_fails_closed() {
        let items = vec![item("item-1", None)];
        let pending = fact_payload(&items, "item-1", "run-1", 'a', 1, 20);
        let original = accepted(&pending);
        let published = publish_reviewed_fact_payloads(None, &[original], "publish-run-1", 20)
            .expect("first publication");

        let mut corrected_snapshot = pending
            .as_fact()
            .expect("pending fact")
            .fact_snapshot
            .clone();
        corrected_snapshot.revision = 2;
        corrected_snapshot.captured_at_unix_ms = 15;
        corrected_snapshot
            .human_overrides
            .push(ResourceIndexHumanFactOverride {
                item_id: Some("item-1".to_owned()),
                value: ResourceIndexFieldValue {
                    field_id: "identity.title".to_owned(),
                    status: ResourceIndexFieldValueStatus::Known,
                    values: vec![json!("Corrected title")],
                    evidence_urls: Vec::new(),
                },
                provenance: ResourceIndexFactProvenance {
                    kind: ResourceIndexFactProvenanceKind::HumanOverride,
                    producer_id: "resource.human_review".to_owned(),
                    run_id: Some("review-run-1".to_owned()),
                    model_ref: None,
                    source_urls: Vec::new(),
                    recorded_at_unix_ms: 15,
                },
            });
        let corrected = build_accepted_fact_review_payload(&pending, corrected_snapshot)
            .expect("corrected review");
        assert_eq!(
            publish_reviewed_fact_payloads(Some(&published), &[corrected], "publish-run-2", 30,)
                .expect_err("reviewed digest conflict")
                .kind(),
            ResourceIndexPendingReviewErrorKind::MergeConflict
        );
    }

    #[test]
    fn publication_rejects_source_drift() {
        let items = vec![item("item-1", None), item("item-2", None)];
        let first = fact_payload(&items, "item-1", "run-1", 'a', 1, 20);
        let wrong_source = fact_payload(&items, "item-2", "run-2", 'b', 1, 30);
        let published =
            publish_reviewed_fact_payloads(None, &[accepted(&first)], "publish-run-1", 20)
                .expect("first publication");
        let error = publish_reviewed_fact_payloads(
            Some(&published),
            &[accepted(&wrong_source)],
            "publish-run-2",
            40,
        )
        .expect_err("source drift");
        assert_eq!(
            error.kind(),
            ResourceIndexPendingReviewErrorKind::SourceMismatch
        );
    }
}
