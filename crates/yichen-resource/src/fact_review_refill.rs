use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxRoute, RESOURCE_INDEX_PROMPT_ATTEMPTS, RESOURCE_INDEX_REVIEW_MAX_REFILL_HISTORY,
    ResourceIndexClassificationFact, ResourceIndexFactKey, ResourceIndexFactProvenanceKind,
    ResourceIndexGeneratedFactValue, ResourceIndexPipelineFieldProducer,
    ResourceIndexPromptCatalog, ResourceIndexReviewRefillAuditEntry,
    ResourceIndexReviewRefillTarget, validate_resource_index_max_output_tokens,
};

use crate::fact_review_queue::{
    ResourceIndexPendingReviewBody, ResourceIndexPendingReviewPayload,
    project_resource_index_pending_fact_refill_draft,
    validate_resource_index_pending_fact_refill_transition,
};
use crate::fact_review_unit::resource_index_fact_review_unit_sha256;
use crate::fact_stage::{
    ResourceFactClassificationOption, ResourceFactFieldContract, ResourceFactFieldScope,
};
use crate::staged_execution_envelope::{
    ResourceStagedExecutionPhase, decode_resource_staged_execution_envelope,
};
use crate::storage::{
    ResourceIndexPendingReviewRecord, ResourceIndexPendingReviewStatus,
    ResourceIndexPendingReviewUnitKind,
};

pub const RESOURCE_INDEX_FACT_REVIEW_REFILL_PLAN_SCHEMA_ID: &str =
    "yichen.resource_index.fact_review_refill_plan";
pub const RESOURCE_INDEX_FACT_REVIEW_REFILL_PLAN_SCHEMA_VERSION: u16 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResourceIndexFactReviewRefillTargetKind {
    Field {
        field_id: String,
        prerequisite_field_ids: Vec<String>,
    },
    Classification,
}

/// One ordered, atomic Stage 1 refill action. `item_instruction` is copied from
/// the Pending payload and is input only; a refill result may never rewrite it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexFactReviewRefillTarget {
    pub ordinal: u32,
    /// `None` identifies the resource package itself.
    pub item_id: Option<String>,
    pub item_instruction: String,
    pub target: ResourceIndexFactReviewRefillTargetKind,
}

/// Backend-only immutable refill plan. It is built from one existing Pending
/// row plus its original frozen prompt catalog and classification definitions.
/// No UI-supplied paths, fields, model routes, or item definitions participate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexFactReviewRefillPlan {
    pub schema_id: String,
    pub schema_version: u16,
    pub owner_id: String,
    pub entry_id: String,
    pub unit_id: String,
    pub batch_id: String,
    pub parent_run_id: String,
    pub expected_queue_revision: u64,
    pub expected_payload_sha256: String,
    pub parent_envelope_sha256: String,
    pub source_fingerprint_sha256: String,
    pub origin_run_id: String,
    pub frozen_route: LlmToolboxRoute,
    pub prompt_catalog: ResourceIndexPromptCatalog,
    pub field_contracts: Vec<ResourceFactFieldContract>,
    pub classification_options: Vec<ResourceFactClassificationOption>,
    pub max_output_tokens: u32,
    pub attempt_limit: u8,
    pub targets: Vec<ResourceIndexFactReviewRefillTarget>,
}

/// Complete output of one unit-level refill worker. Every plan target must occur
/// exactly once. A third-attempt semantic/transport failure is represented by a
/// still-red generated value (normally `Unknown` or `ReviewPending` provenance),
/// so it remains in mandatory human review rather than disappearing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceIndexFactReviewRefillCompletion {
    pub refill_run_id: String,
    pub completed_at_unix_ms: u64,
    pub generated_values: Vec<ResourceIndexGeneratedFactValue>,
    pub classifications: Vec<ResourceIndexClassificationFact>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIndexFactReviewRefillErrorKind {
    InvalidRecord,
    RecordNotPending,
    WrongUnitKind,
    PayloadDigestMismatch,
    BindingConflict,
    PromptCatalogMismatch,
    InvalidFieldContracts,
    InvalidExecutionParameters,
    NoRefillableTargets,
    CompletionMismatch,
    RevisionOverflow,
    InvalidReplacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceIndexFactReviewRefillError {
    kind: ResourceIndexFactReviewRefillErrorKind,
}

impl ResourceIndexFactReviewRefillError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexFactReviewRefillErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceIndexFactReviewRefillError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource fact review refill error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexFactReviewRefillError {}

pub fn build_resource_index_fact_review_refill_plan(
    record: &ResourceIndexPendingReviewRecord,
    prompt_catalog: &ResourceIndexPromptCatalog,
    field_contracts: &[ResourceFactFieldContract],
    classification_options: &[ResourceFactClassificationOption],
    max_output_tokens: u32,
) -> Result<ResourceIndexFactReviewRefillPlan, ResourceIndexFactReviewRefillError> {
    if record.status != ResourceIndexPendingReviewStatus::Pending {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::RecordNotPending,
        ));
    }
    if !matches!(
        record.unit_kind,
        ResourceIndexPendingReviewUnitKind::StandaloneFact
            | ResourceIndexPendingReviewUnitKind::ContainingGroupFact
    ) {
        return Err(error(ResourceIndexFactReviewRefillErrorKind::WrongUnitKind));
    }
    record
        .payload
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
    let payload_sha256 = record
        .payload
        .canonical_sha256()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
    if payload_sha256 != record.payload_sha256 {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::PayloadDigestMismatch,
        ));
    }
    if record.revision == 0 || record.publish_token.is_some() {
        return Err(error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord));
    }
    prompt_catalog
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::PromptCatalogMismatch))?;
    validate_field_contracts(field_contracts)?;
    validate_classification_options(classification_options)?;
    validate_resource_index_max_output_tokens(max_output_tokens)
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidExecutionParameters))?;

    let fact = match &record.payload.body {
        ResourceIndexPendingReviewBody::Fact(fact) => fact,
        ResourceIndexPendingReviewBody::Boundary(_) => {
            return Err(error(ResourceIndexFactReviewRefillErrorKind::WrongUnitKind));
        }
    };
    let parent_envelope = decode_resource_staged_execution_envelope(&record.parent_envelope)
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
    let ResourceStagedExecutionPhase::ReviewReady {
        boundary,
        plan: parent_plan,
        completed_unit_ids,
    } = &parent_envelope.phase
    else {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::BindingConflict,
        ));
    };
    let plan_entry = parent_plan
        .entries
        .iter()
        .find(|entry| entry.unit_id == record.unit_id)
        .ok_or_else(|| error(ResourceIndexFactReviewRefillErrorKind::BindingConflict))?;
    if parent_envelope.binding.entry_id != record.entry_id
        || parent_envelope.binding.run_id != record.parent_run_id
        || parent_envelope.binding.prompt_catalog_revision != prompt_catalog.revision
        || parent_envelope.binding.root.package_name != fact.source_snapshot.package_name
        || parent_envelope.binding.credential.credential_revision
            != fact.source_snapshot.credential_revision
        || boundary.projection.requires_review
        || !boundary.review.is_empty()
        || boundary.projection.source_fingerprint_sha256
            != fact.review_unit.source_fingerprint_sha256
        || completed_unit_ids.len() != parent_plan.entries.len()
        || completed_unit_ids
            .iter()
            .zip(&parent_plan.entries)
            .any(|(completed, entry)| completed != &entry.unit_id)
        || plan_entry.unit_run_id != fact.review_unit.origin_run_id
        || plan_entry.item_ids != fact.review_unit.item_ids
        || plan_entry.containing_group != fact.review_unit.containing_group
        || plan_entry.internal_group_key != fact.review_unit.internal_group_key
        || record.item_ids != fact.review_unit.item_ids
        || record.source_fingerprint_sha256 != fact.review_unit.source_fingerprint_sha256
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::BindingConflict,
        ));
    }

    let human_field_keys = fact
        .fact_snapshot
        .human_overrides
        .iter()
        .map(|value| ResourceIndexFactKey {
            item_id: value.item_id.clone(),
            field_id: value.value.field_id.clone(),
        })
        .collect::<BTreeSet<_>>();
    let draft_field_keys = fact
        .review_draft
        .iter()
        .flat_map(|draft| &draft.decision.field_overrides)
        .map(|value| ResourceIndexFactKey {
            item_id: value.item_id.clone(),
            field_id: value.field_id.clone(),
        })
        .collect::<BTreeSet<_>>();
    let cleared_field_keys = fact
        .review_draft
        .iter()
        .flat_map(|draft| &draft.cleared_field_keys)
        .cloned()
        .collect::<BTreeSet<_>>();
    let draft_classification_item_ids = fact
        .review_draft
        .iter()
        .flat_map(|draft| &draft.decision.classification_overrides)
        .map(|value| value.item_id.as_str())
        .collect::<BTreeSet<_>>();
    let cleared_classification_item_ids = fact
        .review_draft
        .iter()
        .flat_map(|draft| &draft.cleared_classification_item_ids)
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let draft_item_instructions = fact
        .review_draft
        .iter()
        .flat_map(|draft| &draft.decision.item_instruction_updates)
        .map(|value| (value.item_id.as_str(), value.indexing_note.as_str()))
        .collect::<BTreeMap<_, _>>();
    let generated_by_key = fact
        .fact_snapshot
        .generated_values
        .iter()
        .map(|value| {
            (
                ResourceIndexFactKey {
                    item_id: value.item_id.clone(),
                    field_id: value.value.field_id.clone(),
                },
                value,
            )
        })
        .collect::<BTreeMap<_, _>>();
    let contracts_by_id = field_contracts
        .iter()
        .map(|contract| (contract.field_id.as_str(), contract))
        .collect::<BTreeMap<_, _>>();
    let refillable_field_keys = generated_by_key
        .iter()
        .filter_map(|(key, value)| {
            ((!value.value.status.passes_review() || cleared_field_keys.contains(key))
                && !human_field_keys.contains(key)
                && !draft_field_keys.contains(key))
            .then_some(key.clone())
        })
        .collect::<BTreeSet<_>>();
    if refillable_field_keys.iter().any(|key| {
        contracts_by_id
            .get(key.field_id.as_str())
            .is_none_or(|contract| {
                !matches!(
                    (&key.item_id, contract.scope),
                    (
                        None,
                        ResourceFactFieldScope::Package | ResourceFactFieldScope::PackageAndItem,
                    ) | (
                        Some(_),
                        ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem,
                    )
                )
            })
    }) {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::InvalidFieldContracts,
        ));
    }

    let items_by_id = fact
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let classifications_by_id = fact
        .fact_snapshot
        .classifications
        .iter()
        .map(|classification| (classification.item_id.as_str(), classification))
        .collect::<BTreeMap<_, _>>();
    let mut targets = Vec::new();
    for contract in field_contracts {
        let key = ResourceIndexFactKey {
            item_id: None,
            field_id: contract.field_id.clone(),
        };
        if refillable_field_keys.contains(&key) {
            let ordinal = u32::try_from(targets.len())
                .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
            targets.push(ResourceIndexFactReviewRefillTarget {
                ordinal,
                item_id: None,
                item_instruction: String::new(),
                target: ResourceIndexFactReviewRefillTargetKind::Field {
                    field_id: contract.field_id.clone(),
                    prerequisite_field_ids: prerequisite_field_ids(&contract.field_id)
                        .iter()
                        .map(|field_id| (*field_id).to_owned())
                        .collect(),
                },
            });
        }
    }
    for item_id in &fact.review_unit.item_ids {
        let item = items_by_id
            .get(item_id.as_str())
            .ok_or_else(|| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
        for contract in field_contracts {
            let key = ResourceIndexFactKey {
                item_id: Some(item_id.clone()),
                field_id: contract.field_id.clone(),
            };
            if refillable_field_keys.contains(&key) {
                let ordinal = u32::try_from(targets.len())
                    .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
                targets.push(ResourceIndexFactReviewRefillTarget {
                    ordinal,
                    item_id: Some(item_id.clone()),
                    item_instruction: draft_item_instructions
                        .get(item_id.as_str())
                        .map_or_else(|| item.indexing_note.clone(), |value| (*value).to_owned()),
                    target: ResourceIndexFactReviewRefillTargetKind::Field {
                        field_id: contract.field_id.clone(),
                        prerequisite_field_ids: prerequisite_field_ids(&contract.field_id)
                            .iter()
                            .map(|field_id| (*field_id).to_owned())
                            .collect(),
                    },
                });
            }
        }
        if classifications_by_id
            .get(item_id.as_str())
            .is_some_and(|classification| {
                classification.human_override.is_none()
                    && !draft_classification_item_ids.contains(item_id.as_str())
                    && (!classification.is_resolved()
                        || cleared_classification_item_ids.contains(item_id.as_str()))
            })
        {
            if classification_options.is_empty() {
                return Err(error(
                    ResourceIndexFactReviewRefillErrorKind::InvalidFieldContracts,
                ));
            }
            let ordinal = u32::try_from(targets.len())
                .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
            targets.push(ResourceIndexFactReviewRefillTarget {
                ordinal,
                item_id: Some(item_id.clone()),
                item_instruction: draft_item_instructions
                    .get(item_id.as_str())
                    .map_or_else(|| item.indexing_note.clone(), |value| (*value).to_owned()),
                target: ResourceIndexFactReviewRefillTargetKind::Classification,
            });
        }
    }
    if targets.is_empty() {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::NoRefillableTargets,
        ));
    }

    let parent_envelope_sha256 = sha256_hex(
        &serde_json::to_vec(&parent_envelope)
            .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?,
    );
    let attempt_limit = u8::try_from(RESOURCE_INDEX_PROMPT_ATTEMPTS)
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
    Ok(ResourceIndexFactReviewRefillPlan {
        schema_id: RESOURCE_INDEX_FACT_REVIEW_REFILL_PLAN_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_FACT_REVIEW_REFILL_PLAN_SCHEMA_VERSION,
        owner_id: record.owner_id.clone(),
        entry_id: record.entry_id.clone(),
        unit_id: record.unit_id.clone(),
        batch_id: record.batch_id.clone(),
        parent_run_id: record.parent_run_id.clone(),
        expected_queue_revision: record.revision,
        expected_payload_sha256: record.payload_sha256.clone(),
        parent_envelope_sha256,
        source_fingerprint_sha256: record.source_fingerprint_sha256.clone(),
        origin_run_id: fact.review_unit.origin_run_id.clone(),
        frozen_route: parent_envelope.binding.frozen_route,
        prompt_catalog: prompt_catalog.clone(),
        field_contracts: field_contracts.to_vec(),
        classification_options: classification_options.to_vec(),
        max_output_tokens,
        attempt_limit,
        targets,
    })
}

pub fn validate_resource_index_fact_review_refill_plan_against_record(
    plan: &ResourceIndexFactReviewRefillPlan,
    record: &ResourceIndexPendingReviewRecord,
) -> Result<(), ResourceIndexFactReviewRefillError> {
    let rebuilt = build_resource_index_fact_review_refill_plan(
        record,
        &plan.prompt_catalog,
        &plan.field_contracts,
        &plan.classification_options,
        plan.max_output_tokens,
    )?;
    if &rebuilt != plan {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::BindingConflict,
        ));
    }
    Ok(())
}

pub fn merge_resource_index_fact_review_refill_completion(
    plan: &ResourceIndexFactReviewRefillPlan,
    record: &ResourceIndexPendingReviewRecord,
    completion: &ResourceIndexFactReviewRefillCompletion,
) -> Result<ResourceIndexPendingReviewPayload, ResourceIndexFactReviewRefillError> {
    validate_resource_index_fact_review_refill_plan_against_record(plan, record)?;
    if !valid_internal_identifier(&completion.refill_run_id)
        || completion.refill_run_id == plan.origin_run_id
        || completion.completed_at_unix_ms == 0
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::CompletionMismatch,
        ));
    }
    let fact = record
        .payload
        .as_fact()
        .ok_or_else(|| error(ResourceIndexFactReviewRefillErrorKind::WrongUnitKind))?;

    let expected_fields = plan
        .targets
        .iter()
        .filter_map(|target| match &target.target {
            ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                Some((target.item_id.clone(), field_id.clone()))
            }
            ResourceIndexFactReviewRefillTargetKind::Classification => None,
        })
        .collect::<BTreeSet<_>>();
    let expected_classifications = plan
        .targets
        .iter()
        .filter_map(|target| {
            matches!(
                target.target,
                ResourceIndexFactReviewRefillTargetKind::Classification
            )
            .then(|| target.item_id.clone())
            .flatten()
        })
        .collect::<BTreeSet<_>>();
    let generated_by_key = completion
        .generated_values
        .iter()
        .map(|value| {
            (
                (value.item_id.clone(), value.value.field_id.clone()),
                value.clone(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let classifications_by_id = completion
        .classifications
        .iter()
        .map(|classification| (classification.item_id.clone(), classification.clone()))
        .collect::<BTreeMap<_, _>>();
    if generated_by_key.len() != completion.generated_values.len()
        || classifications_by_id.len() != completion.classifications.len()
        || generated_by_key.keys().cloned().collect::<BTreeSet<_>>() != expected_fields
        || classifications_by_id
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>()
            != expected_classifications
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::CompletionMismatch,
        ));
    }
    for value in generated_by_key.values() {
        value
            .value
            .validate()
            .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::CompletionMismatch))?;
        value
            .provenance
            .validate()
            .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::CompletionMismatch))?;
        if !refill_provenance_matches_run(&value.provenance, &completion.refill_run_id)
            || value.provenance.recorded_at_unix_ms > completion.completed_at_unix_ms
        {
            return Err(error(
                ResourceIndexFactReviewRefillErrorKind::CompletionMismatch,
            ));
        }
    }
    for classification in classifications_by_id.values() {
        classification
            .generated
            .validate()
            .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::CompletionMismatch))?;
        if classification.human_override.is_some()
            || !refill_provenance_matches_run(
                &classification.generated.provenance,
                &completion.refill_run_id,
            )
            || classification.generated.provenance.recorded_at_unix_ms
                > completion.completed_at_unix_ms
        {
            return Err(error(
                ResourceIndexFactReviewRefillErrorKind::CompletionMismatch,
            ));
        }
    }

    let mut replacement = fact.clone();
    for generated in &mut replacement.fact_snapshot.generated_values {
        let key = (generated.item_id.clone(), generated.value.field_id.clone());
        if let Some(value) = generated_by_key.get(&key) {
            *generated = value.clone();
        }
    }
    for classification in &mut replacement.fact_snapshot.classifications {
        if let Some(value) = classifications_by_id.get(&classification.item_id) {
            *classification = value.clone();
        }
    }
    replacement.fact_snapshot.revision = replacement
        .fact_snapshot
        .revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceIndexFactReviewRefillErrorKind::RevisionOverflow))?;
    replacement.fact_snapshot.generation = replacement
        .fact_snapshot
        .generation
        .checked_add(1)
        .ok_or_else(|| error(ResourceIndexFactReviewRefillErrorKind::RevisionOverflow))?;
    replacement.fact_snapshot.captured_at_unix_ms = completion.completed_at_unix_ms;
    replacement.review_unit.fact_generation = replacement.fact_snapshot.generation;
    replacement.review_unit.completed_at_unix_ms = completion.completed_at_unix_ms;
    replacement.review_unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(
        &replacement.fact_snapshot,
        &replacement.review_unit.item_ids,
    )
    .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    replacement.facts_receipt.fact_snapshot_revision = replacement.fact_snapshot.revision;
    replacement.facts_receipt.fact_snapshot_sha256 =
        replacement
            .fact_snapshot
            .canonical_sha256()
            .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    replacement.facts_receipt.completed_at_unix_ms = completion.completed_at_unix_ms;
    if replacement.refill_history.len() >= RESOURCE_INDEX_REVIEW_MAX_REFILL_HISTORY {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::RevisionOverflow,
        ));
    }
    let mut audit_targets = plan
        .targets
        .iter()
        .map(|target| match &target.target {
            ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                ResourceIndexReviewRefillTarget::Field {
                    item_id: target.item_id.clone(),
                    field_id: field_id.clone(),
                }
            }
            ResourceIndexFactReviewRefillTargetKind::Classification => {
                ResourceIndexReviewRefillTarget::Classification {
                    item_id: target
                        .item_id
                        .clone()
                        .expect("classification refill targets are item-scoped"),
                }
            }
        })
        .collect::<Vec<_>>();
    audit_targets.sort();
    let audit = ResourceIndexReviewRefillAuditEntry {
        refill_run_id: completion.refill_run_id.clone(),
        unit_id: plan.unit_id.clone(),
        origin_run_id: plan.origin_run_id.clone(),
        input_payload_sha256: plan.expected_payload_sha256.clone(),
        source_fingerprint_sha256: plan.source_fingerprint_sha256.clone(),
        item_ids: replacement.review_unit.item_ids.clone(),
        targets: audit_targets,
        completed_at_unix_ms: completion.completed_at_unix_ms,
    };
    audit
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    replacement.refill_history.push(audit);

    let mut replacement = ResourceIndexPendingReviewPayload::fact(replacement);
    let projected_draft =
        project_resource_index_pending_fact_refill_draft(&record.payload, &replacement)
            .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    let ResourceIndexPendingReviewBody::Fact(replacement_fact) = &mut replacement.body else {
        unreachable!("constructed as Fact");
    };
    replacement_fact.review_draft = projected_draft;
    replacement
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    validate_resource_index_fact_review_refill_replacement(plan, &record.payload, &replacement)?;
    Ok(replacement)
}

pub fn validate_resource_index_fact_review_refill_replacement(
    plan: &ResourceIndexFactReviewRefillPlan,
    current: &ResourceIndexPendingReviewPayload,
    replacement: &ResourceIndexPendingReviewPayload,
) -> Result<(), ResourceIndexFactReviewRefillError> {
    current
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?;
    replacement
        .validate()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    if current
        .canonical_sha256()
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidRecord))?
        != plan.expected_payload_sha256
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::PayloadDigestMismatch,
        ));
    }
    validate_resource_index_pending_fact_refill_transition(current, replacement)
        .map_err(|_| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    validate_replacement_scope(plan, current, replacement)
}

fn validate_replacement_scope(
    plan: &ResourceIndexFactReviewRefillPlan,
    current: &ResourceIndexPendingReviewPayload,
    replacement: &ResourceIndexPendingReviewPayload,
) -> Result<(), ResourceIndexFactReviewRefillError> {
    let (Some(current), Some(replacement)) = (current.as_fact(), replacement.as_fact()) else {
        return Err(error(ResourceIndexFactReviewRefillErrorKind::WrongUnitKind));
    };
    if current.publication_intent != replacement.publication_intent
        || current.source_snapshot != replacement.source_snapshot
        || current.package_script_facts != replacement.package_script_facts
        || current.package_semantics != replacement.package_semantics
        || current.review_scope != replacement.review_scope
        || current.items != replacement.items
        || current.review_unit.unit_id != replacement.review_unit.unit_id
        || current.review_unit.item_ids != replacement.review_unit.item_ids
        || current.review_unit.containing_group != replacement.review_unit.containing_group
        || current.review_unit.internal_group_key != replacement.review_unit.internal_group_key
        || current.review_unit.source_fingerprint_sha256
            != replacement.review_unit.source_fingerprint_sha256
        || current.review_unit.origin_run_id != replacement.review_unit.origin_run_id
        || current.review_unit.status != replacement.review_unit.status
        || current.review_unit.reviewed_at_unix_ms != replacement.review_unit.reviewed_at_unix_ms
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
        || current.facts_receipt.receipt_id != replacement.facts_receipt.receipt_id
        || current.facts_receipt.run_id != replacement.facts_receipt.run_id
        || current.facts_receipt.status != replacement.facts_receipt.status
        || replacement.fact_snapshot.revision != current.fact_snapshot.revision.saturating_add(1)
        || replacement.fact_snapshot.generation
            != current.fact_snapshot.generation.saturating_add(1)
        || replacement.review_unit.fact_generation != replacement.fact_snapshot.generation
        || replacement.review_unit.completed_at_unix_ms
            != replacement.fact_snapshot.captured_at_unix_ms
        || replacement.facts_receipt.fact_snapshot_revision != replacement.fact_snapshot.revision
        || replacement.facts_receipt.completed_at_unix_ms
            != replacement.review_unit.completed_at_unix_ms
        || replacement.refill_history.len() != current.refill_history.len().saturating_add(1)
        || replacement
            .refill_history
            .get(..current.refill_history.len())
            != Some(current.refill_history.as_slice())
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::InvalidReplacement,
        ));
    }

    let field_targets = plan
        .targets
        .iter()
        .filter_map(|target| match &target.target {
            ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                Some((target.item_id.clone(), field_id.clone()))
            }
            ResourceIndexFactReviewRefillTargetKind::Classification => None,
        })
        .collect::<BTreeSet<_>>();
    let classification_targets = plan
        .targets
        .iter()
        .filter_map(|target| {
            matches!(
                target.target,
                ResourceIndexFactReviewRefillTargetKind::Classification
            )
            .then(|| target.item_id.as_deref())
            .flatten()
        })
        .collect::<BTreeSet<_>>();
    if current.fact_snapshot.generated_values.len()
        != replacement.fact_snapshot.generated_values.len()
        || current.fact_snapshot.classifications.len()
            != replacement.fact_snapshot.classifications.len()
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::InvalidReplacement,
        ));
    }
    for (before, after) in current
        .fact_snapshot
        .generated_values
        .iter()
        .zip(&replacement.fact_snapshot.generated_values)
    {
        let key = (before.item_id.clone(), before.value.field_id.clone());
        if key != (after.item_id.clone(), after.value.field_id.clone())
            || (!field_targets.contains(&key) && before != after)
        {
            return Err(error(
                ResourceIndexFactReviewRefillErrorKind::InvalidReplacement,
            ));
        }
    }
    for (before, after) in current
        .fact_snapshot
        .classifications
        .iter()
        .zip(&replacement.fact_snapshot.classifications)
    {
        if before.item_id != after.item_id
            || (!classification_targets.contains(before.item_id.as_str()) && before != after)
            || before.human_override != after.human_override
        {
            return Err(error(
                ResourceIndexFactReviewRefillErrorKind::InvalidReplacement,
            ));
        }
    }
    let appended_audit = replacement
        .refill_history
        .last()
        .ok_or_else(|| error(ResourceIndexFactReviewRefillErrorKind::InvalidReplacement))?;
    let mut expected_audit_targets = plan
        .targets
        .iter()
        .map(|target| match &target.target {
            ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                ResourceIndexReviewRefillTarget::Field {
                    item_id: target.item_id.clone(),
                    field_id: field_id.clone(),
                }
            }
            ResourceIndexFactReviewRefillTargetKind::Classification => {
                ResourceIndexReviewRefillTarget::Classification {
                    item_id: target
                        .item_id
                        .clone()
                        .expect("classification refill targets are item-scoped"),
                }
            }
        })
        .collect::<Vec<_>>();
    expected_audit_targets.sort();
    if appended_audit.unit_id != plan.unit_id
        || appended_audit.origin_run_id != plan.origin_run_id
        || appended_audit.input_payload_sha256 != plan.expected_payload_sha256
        || appended_audit.source_fingerprint_sha256 != plan.source_fingerprint_sha256
        || appended_audit.item_ids != current.review_unit.item_ids
        || appended_audit.targets != expected_audit_targets
        || appended_audit.completed_at_unix_ms != replacement.review_unit.completed_at_unix_ms
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::InvalidReplacement,
        ));
    }
    Ok(())
}

fn refill_provenance_matches_run(
    provenance: &yichen_contracts::ResourceIndexFactProvenance,
    refill_run_id: &str,
) -> bool {
    (provenance.kind == ResourceIndexFactProvenanceKind::ReviewPending
        && provenance.run_id.is_none())
        || (provenance.kind == ResourceIndexFactProvenanceKind::ModelGenerated
            && provenance.run_id.as_deref() == Some(refill_run_id))
}

fn validate_field_contracts(
    field_contracts: &[ResourceFactFieldContract],
) -> Result<(), ResourceIndexFactReviewRefillError> {
    if field_contracts.is_empty()
        || field_contracts.iter().any(|contract| {
            contract.field_id.is_empty()
                || contract.producer != ResourceIndexPipelineFieldProducer::Llm
        })
        || field_contracts
            .iter()
            .map(|contract| contract.field_id.as_str())
            .collect::<BTreeSet<_>>()
            .len()
            != field_contracts.len()
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::InvalidFieldContracts,
        ));
    }
    Ok(())
}

fn validate_classification_options(
    classification_options: &[ResourceFactClassificationOption],
) -> Result<(), ResourceIndexFactReviewRefillError> {
    if classification_options.iter().any(|option| {
        !valid_internal_identifier(&option.classification_id)
            || option.display_name.trim().is_empty()
            || option.explanation.trim().is_empty()
    }) || classification_options
        .iter()
        .map(|option| option.classification_id.as_str())
        .collect::<BTreeSet<_>>()
        .len()
        != classification_options.len()
    {
        return Err(error(
            ResourceIndexFactReviewRefillErrorKind::InvalidFieldContracts,
        ));
    }
    Ok(())
}

fn prerequisite_field_ids(field_id: &str) -> &'static [&'static str] {
    let _ = field_id;
    // Refill preserves prior verified values as soft context, but no unresolved
    // field is allowed to block an independently answerable target.
    &[]
}

fn valid_internal_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

const fn error(kind: ResourceIndexFactReviewRefillErrorKind) -> ResourceIndexFactReviewRefillError {
    ResourceIndexFactReviewRefillError { kind }
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceIndexClassificationFact, ResourceIndexClassificationValue,
        ResourceIndexFactOverridePatch, ResourceIndexFactProvenance, ResourceIndexFieldValue,
        ResourceIndexFieldValueStatus, ResourceIndexItemInstructionPatch,
        ResourceIndexReviewFactDecision, ResourceIndexReviewFactDraft,
        ResourceIndexReviewFactStructureAction, default_resource_index_prompt_catalog,
    };

    use super::*;
    use crate::boundary_review_fact_transition::tests::Fixture;
    use crate::fact_stage::builtin_resource_fact_field_contracts;
    use crate::fact_structure_transition::tests::validated_transition;
    use crate::resource_index_pending_fact_automatic_sha256;

    const TEST_MAX_OUTPUT_TOKENS: u32 = 8_192;

    fn pending_record() -> ResourceIndexPendingReviewRecord {
        let fixture = Fixture::new();
        let transition = validated_transition(
            &fixture,
            ResourceIndexReviewFactStructureAction::CollapseContainingGroup,
        );
        let payload = ResourceIndexPendingReviewPayload::fact(transition.fact);
        let fact = payload.as_fact().expect("Fact payload");
        ResourceIndexPendingReviewRecord {
            owner_id: transition.owner_id,
            unit_id: transition.unit_id,
            entry_id: transition.entry_id,
            batch_id: transition.batch_id,
            parent_run_id: transition.parent_run_id,
            runtime_session_id: transition.runtime_session_id,
            unit_kind: ResourceIndexPendingReviewUnitKind::ContainingGroupFact,
            group_machine_key: fact.review_unit.internal_group_key.clone(),
            item_ids: fact.review_unit.item_ids.clone(),
            payload_sha256: payload.canonical_sha256().expect("payload digest"),
            source_fingerprint_sha256: fact.review_unit.source_fingerprint_sha256.clone(),
            parent_envelope: serde_json::to_value(transition.parent_envelope)
                .expect("parent envelope"),
            status: ResourceIndexPendingReviewStatus::Pending,
            revision: transition.expected_queue_revision,
            publish_token: None,
            created_at_unix_ms: fact.review_unit.completed_at_unix_ms,
            updated_at_unix_ms: fact.review_unit.completed_at_unix_ms,
            payload,
        }
    }

    fn classifications() -> Vec<ResourceFactClassificationOption> {
        vec![ResourceFactClassificationOption {
            classification_id: "document".to_owned(),
            display_name: "文档".to_owned(),
            explanation: "书籍、文章和其他文档资源。".to_owned(),
        }]
    }

    fn field_contracts_for_record(
        record: &ResourceIndexPendingReviewRecord,
    ) -> Vec<ResourceFactFieldContract> {
        let template = builtin_resource_fact_field_contracts()
            .into_iter()
            .next()
            .expect("built-in field template");
        let mut seen = BTreeSet::new();
        record
            .payload
            .as_fact()
            .expect("Fact")
            .fact_snapshot
            .generated_values
            .iter()
            .filter(|value| seen.insert(value.value.field_id.clone()))
            .map(|value| {
                let mut contract = template.clone();
                contract.field_id = value.value.field_id.clone();
                contract.display_name = value.value.field_id.clone();
                contract.explanation = format!("Refill {}", value.value.field_id);
                contract.filling_requirement = format!("Fill only {}", value.value.field_id);
                let has_package = record
                    .payload
                    .as_fact()
                    .expect("Fact")
                    .fact_snapshot
                    .generated_values
                    .iter()
                    .any(|candidate| {
                        candidate.value.field_id == value.value.field_id
                            && candidate.item_id.is_none()
                    });
                let has_item = record
                    .payload
                    .as_fact()
                    .expect("Fact")
                    .fact_snapshot
                    .generated_values
                    .iter()
                    .any(|candidate| {
                        candidate.value.field_id == value.value.field_id
                            && candidate.item_id.is_some()
                    });
                contract.scope = match (has_package, has_item) {
                    (true, false) => ResourceFactFieldScope::Package,
                    (false, true) => ResourceFactFieldScope::Item,
                    (true, true) => ResourceFactFieldScope::PackageAndItem,
                    (false, false) => unreachable!("field originated from generated values"),
                };
                contract
            })
            .collect()
    }

    fn pending_record_with_all_targets() -> ResourceIndexPendingReviewRecord {
        let mut record = pending_record();
        {
            let fact = match &mut record.payload.body {
                ResourceIndexPendingReviewBody::Fact(fact) => fact,
                ResourceIndexPendingReviewBody::Boundary(_) => panic!("Fact"),
            };
            for item in &mut fact.items {
                item.indexing_note = format!("instruction:{}", item.item_id);
            }
            fact.fact_snapshot
                .required_facts
                .push(ResourceIndexFactKey {
                    item_id: None,
                    field_id: "custom.package_note".to_owned(),
                });
            fact.fact_snapshot
                .generated_values
                .push(ResourceIndexGeneratedFactValue {
                    item_id: None,
                    value: ResourceIndexFieldValue {
                        field_id: "custom.package_note".to_owned(),
                        status: ResourceIndexFieldValueStatus::Unknown,
                        values: Vec::new(),
                        evidence_urls: Vec::new(),
                    },
                    provenance: ResourceIndexFactProvenance {
                        kind: ResourceIndexFactProvenanceKind::ReviewPending,
                        producer_id: "resource.fact_review_refill.test".to_owned(),
                        run_id: None,
                        model_ref: None,
                        source_urls: Vec::new(),
                        recorded_at_unix_ms: fact.review_unit.completed_at_unix_ms,
                    },
                });
            fact.fact_snapshot.required_facts.sort();
            fact.fact_snapshot.generated_values.sort_by(|left, right| {
                (&left.item_id, &left.value.field_id).cmp(&(&right.item_id, &right.value.field_id))
            });
            fact.fact_snapshot.classifications = fact
                .review_unit
                .item_ids
                .iter()
                .map(|item_id| ResourceIndexClassificationFact {
                    item_id: item_id.clone(),
                    generated: ResourceIndexClassificationValue {
                        status: ResourceIndexFieldValueStatus::Unknown,
                        classification_id: None,
                        confidence_basis_points: None,
                        rationale: None,
                        provenance: ResourceIndexFactProvenance {
                            kind: ResourceIndexFactProvenanceKind::ReviewPending,
                            producer_id: "resource.fact_review_refill.test".to_owned(),
                            run_id: None,
                            model_ref: None,
                            source_urls: Vec::new(),
                            recorded_at_unix_ms: fact.review_unit.completed_at_unix_ms,
                        },
                    },
                    human_override: None,
                })
                .collect();
            fact.review_unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(
                &fact.fact_snapshot,
                &fact.review_unit.item_ids,
            )
            .expect("unit digest");
            fact.facts_receipt.fact_snapshot_sha256 = fact
                .fact_snapshot
                .canonical_sha256()
                .expect("snapshot digest");
        }
        record.payload_sha256 = record.payload.canonical_sha256().expect("digest");
        record
    }

    fn completion_for_plan(
        plan: &ResourceIndexFactReviewRefillPlan,
        refill_run_id: &str,
        completed_at_unix_ms: u64,
    ) -> ResourceIndexFactReviewRefillCompletion {
        let provenance = || ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_review_refill.test".to_owned(),
            run_id: Some(refill_run_id.to_owned()),
            model_ref: Some("ollama/qwen-test".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: completed_at_unix_ms,
        };
        let mut generated_values = Vec::new();
        let mut classifications = Vec::new();
        for target in &plan.targets {
            match &target.target {
                ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                    generated_values.push(ResourceIndexGeneratedFactValue {
                        item_id: target.item_id.clone(),
                        value: ResourceIndexFieldValue {
                            field_id: field_id.clone(),
                            status: ResourceIndexFieldValueStatus::Known,
                            values: vec![serde_json::json!(format!(
                                "refilled:{}:{field_id}",
                                target.item_id.as_deref().unwrap_or("package")
                            ))],
                            evidence_urls: Vec::new(),
                        },
                        provenance: provenance(),
                    });
                }
                ResourceIndexFactReviewRefillTargetKind::Classification => {
                    classifications.push(ResourceIndexClassificationFact {
                        item_id: target.item_id.clone().expect("classification target item"),
                        generated: ResourceIndexClassificationValue {
                            status: ResourceIndexFieldValueStatus::Known,
                            classification_id: Some("document".to_owned()),
                            confidence_basis_points: Some(9_000),
                            rationale: Some("无外部引用".to_owned()),
                            provenance: provenance(),
                        },
                        human_override: None,
                    });
                }
            }
        }
        ResourceIndexFactReviewRefillCompletion {
            refill_run_id: refill_run_id.to_owned(),
            completed_at_unix_ms,
            generated_values,
            classifications,
        }
    }

    fn pending_record_with_draft() -> (
        ResourceIndexPendingReviewRecord,
        ResourceIndexFactKey,
        ResourceIndexFactKey,
    ) {
        let mut record = pending_record_with_all_targets();
        let (manual_key, cleared_key, item_id, draft_time) = {
            let fact = record.payload.as_fact().expect("Fact");
            let keys = fact
                .fact_snapshot
                .generated_values
                .iter()
                .map(|value| ResourceIndexFactKey {
                    item_id: value.item_id.clone(),
                    field_id: value.value.field_id.clone(),
                })
                .collect::<Vec<_>>();
            assert!(keys.len() >= 2);
            (
                keys[0].clone(),
                keys[1].clone(),
                fact.review_unit.item_ids[0].clone(),
                fact.review_unit.completed_at_unix_ms + 1,
            )
        };
        {
            let fact = match &mut record.payload.body {
                ResourceIndexPendingReviewBody::Fact(fact) => fact,
                ResourceIndexPendingReviewBody::Boundary(_) => panic!("Fact"),
            };
            let cleared_generated = fact
                .fact_snapshot
                .generated_values
                .iter_mut()
                .find(|value| {
                    value.item_id == cleared_key.item_id
                        && value.value.field_id == cleared_key.field_id
                })
                .expect("cleared target");
            cleared_generated.value.status = ResourceIndexFieldValueStatus::Known;
            cleared_generated.value.values = vec![serde_json::json!("automatic-before-clear")];
            fact.review_unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(
                &fact.fact_snapshot,
                &fact.review_unit.item_ids,
            )
            .expect("unit digest");
            fact.facts_receipt.fact_snapshot_sha256 = fact
                .fact_snapshot
                .canonical_sha256()
                .expect("snapshot digest");
        }
        let automatic_sha256 = resource_index_pending_fact_automatic_sha256(&record.payload)
            .expect("updated automatic digest");
        {
            let fact = match &mut record.payload.body {
                ResourceIndexPendingReviewBody::Fact(fact) => fact,
                ResourceIndexPendingReviewBody::Boundary(_) => panic!("Fact"),
            };
            fact.review_draft = Some(ResourceIndexReviewFactDraft {
                entry_id: record.entry_id.clone(),
                unit_id: record.unit_id.clone(),
                base_automatic_payload_sha256: automatic_sha256,
                item_ids: fact.review_unit.item_ids.clone(),
                decision: ResourceIndexReviewFactDecision {
                    structure_action: None,
                    field_overrides: vec![ResourceIndexFactOverridePatch {
                        item_id: manual_key.item_id.clone(),
                        field_id: manual_key.field_id.clone(),
                        replacement: Some(ResourceIndexFieldValue {
                            field_id: manual_key.field_id.clone(),
                            status: ResourceIndexFieldValueStatus::Known,
                            values: vec![serde_json::json!("human-value")],
                            evidence_urls: Vec::new(),
                        }),
                        provenance: ResourceIndexFactProvenance {
                            kind: ResourceIndexFactProvenanceKind::HumanOverride,
                            producer_id: "resource.fact_review.human".to_owned(),
                            run_id: None,
                            model_ref: None,
                            source_urls: Vec::new(),
                            recorded_at_unix_ms: draft_time,
                        },
                    }],
                    classification_overrides: Vec::new(),
                    item_instruction_updates: vec![ResourceIndexItemInstructionPatch {
                        item_id,
                        indexing_note: "只依据此项目的正式资料重新填写".to_owned(),
                    }],
                    review_acknowledgements: None,
                },
                cleared_field_keys: vec![cleared_key.clone()],
                cleared_classification_item_ids: Vec::new(),
                review_acknowledgements: None,
                updated_at_unix_ms: draft_time,
            });
        }
        record.payload.validate().expect("valid draft payload");
        record.payload_sha256 = record.payload.canonical_sha256().expect("payload digest");
        (record, manual_key, cleared_key)
    }

    #[test]
    fn plan_uses_pending_queue_truth_and_orders_fields_before_classification() {
        let record = pending_record_with_all_targets();
        let item_ids = record
            .payload
            .as_fact()
            .expect("Fact")
            .review_unit
            .item_ids
            .clone();

        let fields = field_contracts_for_record(&record);
        let catalog = default_resource_index_prompt_catalog();
        let plan = build_resource_index_fact_review_refill_plan(
            &record,
            &catalog,
            &fields,
            &classifications(),
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("refill plan");

        assert_eq!(plan.unit_id, record.unit_id);
        assert_eq!(plan.expected_payload_sha256, record.payload_sha256);
        assert_eq!(plan.expected_queue_revision, record.revision);
        assert_eq!(plan.prompt_catalog, catalog);
        assert_eq!(plan.attempt_limit, 3);
        assert_eq!(plan.frozen_route.channel_id, "ollama");
        assert_eq!(
            plan.targets
                .iter()
                .map(|target| target.ordinal)
                .collect::<Vec<_>>(),
            (0..u32::try_from(plan.targets.len()).expect("bounded")).collect::<Vec<_>>()
        );
        let package_targets = plan
            .targets
            .iter()
            .filter(|target| target.item_id.is_none())
            .collect::<Vec<_>>();
        assert_eq!(package_targets.len(), 2);
        assert!(
            package_targets
                .iter()
                .all(|target| target.item_instruction.is_empty())
        );
        assert_eq!(
            package_targets
                .iter()
                .filter_map(|target| match &target.target {
                    ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                        Some(field_id.as_str())
                    }
                    ResourceIndexFactReviewRefillTargetKind::Classification => None,
                })
                .collect::<Vec<_>>(),
            vec!["custom.package_note", "package_note"]
        );
        let item_fields = fields
            .iter()
            .filter(|field| {
                matches!(
                    field.scope,
                    ResourceFactFieldScope::Item | ResourceFactFieldScope::PackageAndItem
                )
            })
            .collect::<Vec<_>>();

        for item_id in &item_ids {
            let item_targets = plan
                .targets
                .iter()
                .filter(|target| target.item_id.as_ref() == Some(item_id))
                .collect::<Vec<_>>();
            assert_eq!(item_targets.len(), item_fields.len() + 1);
            assert_eq!(
                item_targets
                    .iter()
                    .filter_map(|target| match &target.target {
                        ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. } => {
                            Some(field_id.as_str())
                        }
                        ResourceIndexFactReviewRefillTargetKind::Classification => None,
                    })
                    .collect::<Vec<_>>(),
                item_fields
                    .iter()
                    .map(|field| field.field_id.as_str())
                    .collect::<Vec<_>>()
            );
            assert!(matches!(
                item_targets.last().expect("classification").target,
                ResourceIndexFactReviewRefillTargetKind::Classification
            ));
            assert!(
                item_targets
                    .iter()
                    .all(|target| { target.item_instruction == format!("instruction:{item_id}") })
            );
        }
        let first_field = plan
            .targets
            .iter()
            .find(|target| {
                matches!(
                    &target.target,
                    ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. }
                        if field_id == &fields[0].field_id
                )
            })
            .expect("first field");
        assert!(matches!(
            &first_field.target,
            ResourceIndexFactReviewRefillTargetKind::Field {
                prerequisite_field_ids,
                ..
            } if prerequisite_field_ids.is_empty()
        ));
    }

    #[test]
    fn plan_reports_no_targets_only_after_every_classification_is_known() {
        let mut record = pending_record_with_all_targets();
        let fields = field_contracts_for_record(&record);
        let catalog = default_resource_index_prompt_catalog();
        let options = classifications();
        let first_plan = build_resource_index_fact_review_refill_plan(
            &record,
            &catalog,
            &fields,
            &options,
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("initial refill plan");
        let completed_at_unix_ms = record.updated_at_unix_ms + 10;
        let completion = completion_for_plan(
            &first_plan,
            "refill-run-classifications-known",
            completed_at_unix_ms,
        );
        record.payload =
            merge_resource_index_fact_review_refill_completion(&first_plan, &record, &completion)
                .expect("all-black replacement");
        record.revision += 1;
        record.updated_at_unix_ms = completed_at_unix_ms;
        record.payload_sha256 = record
            .payload
            .canonical_sha256()
            .expect("replacement digest");

        assert_eq!(
            build_resource_index_fact_review_refill_plan(
                &record,
                &catalog,
                &fields,
                &options,
                TEST_MAX_OUTPUT_TOKENS,
            )
            .expect_err("all-black row has no refillable target")
            .kind(),
            ResourceIndexFactReviewRefillErrorKind::NoRefillableTargets
        );

        let expected_item_id = {
            let fact = match &mut record.payload.body {
                ResourceIndexPendingReviewBody::Fact(fact) => fact,
                ResourceIndexPendingReviewBody::Boundary(_) => panic!("Fact"),
            };
            let classification = fact
                .fact_snapshot
                .classifications
                .first_mut()
                .expect("classification");
            classification.generated.status = ResourceIndexFieldValueStatus::NeedsConfirmation;
            classification.generated.classification_id = None;
            classification.generated.confidence_basis_points = None;
            let item_id = classification.item_id.clone();
            fact.review_unit.unit_fact_sha256 = resource_index_fact_review_unit_sha256(
                &fact.fact_snapshot,
                &fact.review_unit.item_ids,
            )
            .expect("unit digest");
            fact.facts_receipt.fact_snapshot_sha256 = fact
                .fact_snapshot
                .canonical_sha256()
                .expect("snapshot digest");
            item_id
        };
        record.payload_sha256 = record
            .payload
            .canonical_sha256()
            .expect("red payload digest");
        record.payload.validate().expect("valid red classification");

        let plan = build_resource_index_fact_review_refill_plan(
            &record,
            &catalog,
            &fields,
            &options,
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("red classification is refillable");
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(
            plan.targets[0].item_id.as_deref(),
            Some(expected_item_id.as_str())
        );
        assert!(matches!(
            plan.targets[0].target,
            ResourceIndexFactReviewRefillTargetKind::Classification
        ));
    }

    #[test]
    fn plan_rejects_publishing_boundary_and_payload_drift() {
        let base = pending_record();
        let fields = field_contracts_for_record(&base);
        let catalog = default_resource_index_prompt_catalog();
        let options = classifications();

        let mut publishing = base.clone();
        publishing.status = ResourceIndexPendingReviewStatus::Publishing;
        publishing.publish_token = Some("publish-1".to_owned());
        assert_eq!(
            build_resource_index_fact_review_refill_plan(
                &publishing,
                &catalog,
                &fields,
                &options,
                TEST_MAX_OUTPUT_TOKENS,
            )
            .expect_err("Publishing must fail")
            .kind(),
            ResourceIndexFactReviewRefillErrorKind::RecordNotPending
        );

        let mut drifted = base.clone();
        drifted.payload_sha256 = "f".repeat(64);
        assert_eq!(
            build_resource_index_fact_review_refill_plan(
                &drifted,
                &catalog,
                &fields,
                &options,
                TEST_MAX_OUTPUT_TOKENS,
            )
            .expect_err("payload drift must fail")
            .kind(),
            ResourceIndexFactReviewRefillErrorKind::PayloadDigestMismatch
        );

        let mut boundary = base;
        boundary.unit_kind = ResourceIndexPendingReviewUnitKind::Boundary;
        assert_eq!(
            build_resource_index_fact_review_refill_plan(
                &boundary,
                &catalog,
                &fields,
                &options,
                TEST_MAX_OUTPUT_TOKENS,
            )
            .expect_err("Boundary must fail")
            .kind(),
            ResourceIndexFactReviewRefillErrorKind::WrongUnitKind
        );
    }

    #[test]
    fn plan_and_merge_preserve_manual_draft_and_clear_only_successful_tombstones() {
        let (record, manual_key, cleared_key) = pending_record_with_draft();
        let fields = field_contracts_for_record(&record);
        let plan = build_resource_index_fact_review_refill_plan(
            &record,
            &default_resource_index_prompt_catalog(),
            &fields,
            &classifications(),
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("refill plan");
        assert!(!plan.targets.iter().any(|target| {
            matches!(
                &target.target,
                ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. }
                    if target.item_id == manual_key.item_id
                        && field_id == &manual_key.field_id
            )
        }));
        assert!(plan.targets.iter().any(|target| {
            matches!(
                &target.target,
                ResourceIndexFactReviewRefillTargetKind::Field { field_id, .. }
                    if target.item_id == cleared_key.item_id
                        && field_id == &cleared_key.field_id
            )
        }));
        let instruction_item_id = record
            .payload
            .as_fact()
            .expect("Fact")
            .review_draft
            .as_ref()
            .expect("draft")
            .decision
            .item_instruction_updates[0]
            .item_id
            .as_str();
        let instructed_targets = plan
            .targets
            .iter()
            .filter(|target| target.item_id.as_deref() == Some(instruction_item_id))
            .collect::<Vec<_>>();
        assert!(!instructed_targets.is_empty());
        assert!(
            instructed_targets
                .iter()
                .all(|target| target.item_instruction == "只依据此项目的正式资料重新填写")
        );

        let completed_at_unix_ms = record
            .payload
            .as_fact()
            .expect("Fact")
            .review_unit
            .completed_at_unix_ms
            + 2;
        let completion = completion_for_plan(&plan, "review-refill-run-1", completed_at_unix_ms);
        let replacement =
            merge_resource_index_fact_review_refill_completion(&plan, &record, &completion)
                .expect("merge refill");
        validate_resource_index_pending_fact_refill_transition(&record.payload, &replacement)
            .expect("queue transition");
        let before = record.payload.as_fact().expect("Fact");
        let after = replacement.as_fact().expect("Fact");
        assert_eq!(after.items, before.items);
        assert_eq!(
            after
                .review_draft
                .as_ref()
                .expect("manual draft remains")
                .decision
                .field_overrides,
            before
                .review_draft
                .as_ref()
                .expect("draft")
                .decision
                .field_overrides
        );
        assert_eq!(
            after
                .review_draft
                .as_ref()
                .expect("manual draft remains")
                .decision
                .item_instruction_updates,
            before
                .review_draft
                .as_ref()
                .expect("draft")
                .decision
                .item_instruction_updates
        );
        assert!(
            after
                .review_draft
                .as_ref()
                .expect("manual draft remains")
                .cleared_field_keys
                .is_empty()
        );
        assert_eq!(
            after
                .review_draft
                .as_ref()
                .expect("manual draft remains")
                .base_automatic_payload_sha256,
            resource_index_pending_fact_automatic_sha256(&replacement)
                .expect("replacement automatic digest")
        );
        let audit = after.refill_history.last().expect("refill audit");
        assert_eq!(audit.refill_run_id, "review-refill-run-1");
        assert_eq!(audit.input_payload_sha256, record.payload_sha256);
        assert_eq!(
            after.review_unit.origin_run_id,
            before.review_unit.origin_run_id
        );
    }

    #[test]
    fn known_classification_refill_clears_its_review_tombstone() {
        let mut record = pending_record_with_all_targets();
        let fields = field_contracts_for_record(&record);
        let catalog = default_resource_index_prompt_catalog();
        let options = classifications();
        let initial_plan = build_resource_index_fact_review_refill_plan(
            &record,
            &catalog,
            &fields,
            &options,
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("initial plan");
        let first_completed_at = record.updated_at_unix_ms + 10;
        let initial_completion =
            completion_for_plan(&initial_plan, "review-refill-initial", first_completed_at);
        record.payload = merge_resource_index_fact_review_refill_completion(
            &initial_plan,
            &record,
            &initial_completion,
        )
        .expect("all-black replacement");
        record.revision += 1;
        record.updated_at_unix_ms = first_completed_at;

        let cleared_item_id =
            record.payload.as_fact().expect("Fact").review_unit.item_ids[0].clone();
        let automatic_sha256 = resource_index_pending_fact_automatic_sha256(&record.payload)
            .expect("automatic digest");
        {
            let fact = match &mut record.payload.body {
                ResourceIndexPendingReviewBody::Fact(fact) => fact,
                ResourceIndexPendingReviewBody::Boundary(_) => panic!("Fact"),
            };
            fact.review_draft = Some(ResourceIndexReviewFactDraft {
                entry_id: record.entry_id.clone(),
                unit_id: record.unit_id.clone(),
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
                cleared_classification_item_ids: vec![cleared_item_id.clone()],
                review_acknowledgements: None,
                updated_at_unix_ms: first_completed_at + 1,
            });
        }
        record
            .payload
            .validate()
            .expect("valid cleared classification");
        record.payload_sha256 = record.payload.canonical_sha256().expect("payload digest");

        let plan = build_resource_index_fact_review_refill_plan(
            &record,
            &catalog,
            &fields,
            &options,
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("cleared known classification is refillable");
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(plan.targets[0].item_id.as_ref(), Some(&cleared_item_id));
        assert!(matches!(
            plan.targets[0].target,
            ResourceIndexFactReviewRefillTargetKind::Classification
        ));
        let completion = completion_for_plan(
            &plan,
            "review-refill-classification",
            first_completed_at + 2,
        );
        let replacement =
            merge_resource_index_fact_review_refill_completion(&plan, &record, &completion)
                .expect("classification replacement");
        validate_resource_index_pending_fact_refill_transition(&record.payload, &replacement)
            .expect("classification refill transition");
        assert!(
            replacement.as_fact().expect("Fact").review_draft.is_none(),
            "the successfully refilled classification tombstone must be removed"
        );
    }

    #[test]
    fn third_attempt_failure_keeps_tombstone_and_old_origin_or_tamper_is_rejected() {
        let (record, _manual_key, cleared_key) = pending_record_with_draft();
        let fields = field_contracts_for_record(&record);
        let plan = build_resource_index_fact_review_refill_plan(
            &record,
            &default_resource_index_prompt_catalog(),
            &fields,
            &classifications(),
            TEST_MAX_OUTPUT_TOKENS,
        )
        .expect("refill plan");
        let completed_at_unix_ms = record
            .payload
            .as_fact()
            .expect("Fact")
            .review_unit
            .completed_at_unix_ms
            + 2;
        let mut failed = completion_for_plan(&plan, "review-refill-run-2", completed_at_unix_ms);
        let failed_value = failed
            .generated_values
            .iter_mut()
            .find(|value| {
                value.item_id == cleared_key.item_id && value.value.field_id == cleared_key.field_id
            })
            .expect("cleared target output");
        failed_value.value.status = ResourceIndexFieldValueStatus::Unknown;
        failed_value.value.values.clear();
        failed_value.provenance = ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ReviewPending,
            producer_id: "resource.fact_review_refill.exhausted".to_owned(),
            run_id: None,
            model_ref: None,
            source_urls: Vec::new(),
            recorded_at_unix_ms: completed_at_unix_ms,
        };
        let replacement =
            merge_resource_index_fact_review_refill_completion(&plan, &record, &failed)
                .expect("bounded failure remains reviewable");
        assert!(
            replacement
                .as_fact()
                .expect("Fact")
                .review_draft
                .as_ref()
                .expect("tombstone remains")
                .cleared_field_keys
                .contains(&cleared_key)
        );

        let mut forged = completion_for_plan(&plan, &plan.origin_run_id, completed_at_unix_ms);
        forged.refill_run_id = plan.origin_run_id.clone();
        assert_eq!(
            merge_resource_index_fact_review_refill_completion(&plan, &record, &forged)
                .expect_err("refill cannot impersonate origin")
                .kind(),
            ResourceIndexFactReviewRefillErrorKind::CompletionMismatch
        );

        let mut tampered = replacement;
        let ResourceIndexPendingReviewBody::Fact(fact) = &mut tampered.body else {
            panic!("Fact");
        };
        fact.items[0].indexing_note.push_str("-tampered");
        assert_eq!(
            validate_resource_index_fact_review_refill_replacement(
                &plan,
                &record.payload,
                &tampered
            )
            .expect_err("non-target item edits are immutable")
            .kind(),
            ResourceIndexFactReviewRefillErrorKind::InvalidReplacement
        );
    }
}
