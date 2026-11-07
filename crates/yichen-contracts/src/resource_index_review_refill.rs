use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_INDEX_FACT_MAX_ENTRIES, RESOURCE_INDEX_FACT_MAX_ITEMS,
    RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS,
};

pub const RESOURCE_INDEX_REVIEW_MAX_REFILL_HISTORY: usize = 64;

/// Stable identity of one existing PostgreSQL Pending review unit.
///
/// The refill command never accepts paths, item definitions, or index settings
/// from the UI. The backend resolves all private execution data from this
/// optimistic queue fence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillUnitRef {
    pub entry_id: String,
    pub unit_id: String,
    pub payload_sha256: String,
}

/// Starts a bounded AI refill over existing Fact Pending rows.
///
/// Unit order is intentionally preserved: the desktop resolves these refs
/// against the canonical queue order and rejects duplicates or stale digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillRequest {
    pub units: Vec<ResourceIndexReviewRefillUnitRef>,
}

/// Terminal disposition of one requested review unit.
///
/// A successful worker may still leave unresolved targets. `Succeeded`
/// therefore means that the unit workflow finished and its result, when there
/// was one, passed the durable queue CAS. It does not bypass human review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexReviewRefillUnitOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

/// Truthful completion result for one requested queue fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillUnitResult {
    pub unit: ResourceIndexReviewRefillUnitRef,
    pub outcome: ResourceIndexReviewRefillUnitOutcome,
    /// True only after the real model worker was entered.
    pub attempted: bool,
    /// True only after a replacement payload was committed by queue CAS.
    pub payload_replaced: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub target_count: u64,
    /// Targets that changed from unresolved effective Pending state to a value
    /// that can be saved as black without a human replacement: `Known` or
    /// `NotAvailable` for fields, and `Known` for classification.
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resolved_target_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unresolved_target_count: u64,
    pub diagnostic_code: String,
}

/// Derived batch statistics. Unit outcomes are a strict partition while
/// attempted, updated, improved, and unresolved are explicit orthogonal facts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillSummary {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub attempted_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub succeeded_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub improved_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unresolved_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub failed_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub cancelled_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resolved_target_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unresolved_target_count: u64,
}

/// Synchronous completion report for the whole ordered refill request.
///
/// The command awaits every unit until completion, failure, or cancellation.
/// This result is not an acceptance receipt and never removes the mandatory
/// review-table save gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillResult {
    pub refill_id: String,
    pub unit_results: Vec<ResourceIndexReviewRefillUnitResult>,
    pub summary: ResourceIndexReviewRefillSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillCancelRequest {
    /// Omitted by the review page while its start invocation is still pending.
    /// The backend then resolves the owner's single active refill group.
    #[serde(default)]
    pub refill_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReviewRefillCancelResult {
    pub refill_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub cancelled_unit_count: u64,
    pub resources_released: bool,
    pub diagnostic_code: String,
}

/// One exact automatic value slot addressed by a review-table refill.
///
/// These targets are deliberately item-scoped. Stage 1 Pending review units
/// never contain package-scoped model facts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResourceIndexReviewRefillTarget {
    Field {
        /// `None` addresses a package-scoped generated fact.
        item_id: Option<String>,
        field_id: String,
    },
    Classification {
        item_id: String,
    },
}

/// Immutable lineage appended to a Pending Fact payload after one real model
/// refill finishes.
///
/// `input_payload_sha256` is the optimistic PostgreSQL CAS fence. The digest of
/// the resulting payload commits to this record and to every generated value.
/// The next history entry, if any, then names that digest as its input, forming
/// an append-only chain without a self-referential output digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexReviewRefillAuditEntry {
    pub refill_run_id: String,
    pub unit_id: String,
    pub origin_run_id: String,
    pub input_payload_sha256: String,
    pub source_fingerprint_sha256: String,
    pub item_ids: Vec<String>,
    pub targets: Vec<ResourceIndexReviewRefillTarget>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

impl ResourceIndexReviewRefillUnitRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("review_refill.entry_id", &self.entry_id)?;
        validate_identifier("review_refill.unit_id", &self.unit_id)?;
        if !valid_sha256(&self.payload_sha256) {
            return Err(ContractValidationError::new(
                "review_refill.payload_sha256",
                "must be a lowercase SHA-256 digest",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexReviewRefillRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_refill_units(&self.units)
    }
}

impl ResourceIndexReviewRefillUnitResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.unit.validate()?;
        validate_identifier(
            "review_refill.unit_result.diagnostic_code",
            &self.diagnostic_code,
        )?;
        if self.target_count > RESOURCE_INDEX_FACT_MAX_ENTRIES as u64
            || self.resolved_target_count > self.target_count
            || self.unresolved_target_count > self.target_count
            || self
                .resolved_target_count
                .checked_add(self.unresolved_target_count)
                != Some(self.target_count)
        {
            return Err(ContractValidationError::new(
                "review_refill.unit_result.targets",
                "target counts must be bounded and conserved",
            ));
        }
        match self.outcome {
            ResourceIndexReviewRefillUnitOutcome::Succeeded => {
                if self.payload_replaced != self.attempted
                    || (!self.attempted && self.target_count != 0)
                {
                    return Err(ContractValidationError::new(
                        "review_refill.unit_result.succeeded",
                        "a succeeded model attempt must commit its replacement; a no-op has no targets",
                    ));
                }
            }
            ResourceIndexReviewRefillUnitOutcome::Failed
            | ResourceIndexReviewRefillUnitOutcome::Cancelled => {
                if self.payload_replaced || self.resolved_target_count != 0 {
                    return Err(ContractValidationError::new(
                        "review_refill.unit_result.terminal",
                        "failed or cancelled units cannot claim a replacement or improvement",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl ResourceIndexReviewRefillResult {
    pub fn from_unit_results(
        refill_id: String,
        request: &ResourceIndexReviewRefillRequest,
        unit_results: Vec<ResourceIndexReviewRefillUnitResult>,
    ) -> Result<Self, ContractValidationError> {
        let result = Self {
            refill_id,
            summary: derive_refill_summary(request, &unit_results),
            unit_results,
        };
        result.validate(request)?;
        Ok(result)
    }

    pub fn validate(
        &self,
        request: &ResourceIndexReviewRefillRequest,
    ) -> Result<(), ContractValidationError> {
        validate_identifier("review_refill.refill_id", &self.refill_id)?;
        request.validate()?;
        if self.unit_results.len() != request.units.len()
            || self
                .unit_results
                .iter()
                .zip(&request.units)
                .any(|(result, requested)| &result.unit != requested)
        {
            return Err(ContractValidationError::new(
                "review_refill.unit_results",
                "must report every requested queue fence exactly once and in order",
            ));
        }
        for unit in &self.unit_results {
            unit.validate()?;
        }
        if derive_refill_summary(request, &self.unit_results) != self.summary
            || self
                .summary
                .succeeded_unit_count
                .checked_add(self.summary.failed_unit_count)
                .and_then(|count| count.checked_add(self.summary.cancelled_unit_count))
                != Some(self.summary.requested_unit_count)
        {
            return Err(ContractValidationError::new(
                "review_refill.summary",
                "must be the conserved derivation of the per-unit results",
            ));
        }
        Ok(())
    }
}

fn derive_refill_summary(
    request: &ResourceIndexReviewRefillRequest,
    unit_results: &[ResourceIndexReviewRefillUnitResult],
) -> ResourceIndexReviewRefillSummary {
    let count = |predicate: fn(&ResourceIndexReviewRefillUnitResult) -> bool| {
        unit_results.iter().filter(|unit| predicate(unit)).count() as u64
    };
    ResourceIndexReviewRefillSummary {
        requested_unit_count: request.units.len() as u64,
        attempted_unit_count: count(|unit| unit.attempted),
        succeeded_unit_count: count(|unit| {
            unit.outcome == ResourceIndexReviewRefillUnitOutcome::Succeeded
        }),
        updated_unit_count: count(|unit| unit.payload_replaced),
        improved_unit_count: count(|unit| unit.resolved_target_count > 0),
        unresolved_unit_count: count(|unit| unit.unresolved_target_count > 0),
        failed_unit_count: count(|unit| {
            unit.outcome == ResourceIndexReviewRefillUnitOutcome::Failed
        }),
        cancelled_unit_count: count(|unit| {
            unit.outcome == ResourceIndexReviewRefillUnitOutcome::Cancelled
        }),
        resolved_target_count: unit_results
            .iter()
            .map(|unit| unit.resolved_target_count)
            .sum(),
        unresolved_target_count: unit_results
            .iter()
            .map(|unit| unit.unresolved_target_count)
            .sum(),
    }
}

impl ResourceIndexReviewRefillCancelRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(refill_id) = &self.refill_id {
            validate_identifier("review_refill_cancel.refill_id", refill_id)?;
        }
        Ok(())
    }
}

impl ResourceIndexReviewRefillCancelResult {
    pub fn validate(
        &self,
        request: &ResourceIndexReviewRefillCancelRequest,
    ) -> Result<(), ContractValidationError> {
        request.validate()?;
        validate_identifier("review_refill_cancel.refill_id", &self.refill_id)?;
        validate_identifier(
            "review_refill_cancel.diagnostic_code",
            &self.diagnostic_code,
        )?;
        if request
            .refill_id
            .as_ref()
            .is_some_and(|expected| expected != &self.refill_id)
            || self.cancelled_unit_count == 0
        {
            return Err(ContractValidationError::new(
                "review_refill_cancel",
                "must report the exact active refill group and at least one cancelled unit",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexReviewRefillTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Field { item_id, field_id } => {
                if let Some(item_id) = item_id {
                    validate_identifier("review_refill.target.item_id", item_id)?;
                }
                validate_identifier("review_refill.target.field_id", field_id)
            }
            Self::Classification { item_id } => {
                validate_identifier("review_refill.target.item_id", item_id)
            }
        }
    }

    #[must_use]
    pub fn item_id(&self) -> Option<&str> {
        match self {
            Self::Field { item_id, .. } => item_id.as_deref(),
            Self::Classification { item_id } => Some(item_id),
        }
    }
}

impl ResourceIndexReviewRefillAuditEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("review_refill.audit.refill_run_id", &self.refill_run_id)?;
        validate_identifier("review_refill.audit.unit_id", &self.unit_id)?;
        validate_identifier("review_refill.audit.origin_run_id", &self.origin_run_id)?;
        if self.refill_run_id == self.origin_run_id
            || !valid_sha256(&self.input_payload_sha256)
            || !valid_sha256(&self.source_fingerprint_sha256)
            || self.completed_at_unix_ms == 0
            || self.item_ids.is_empty()
            || self.item_ids.len() > RESOURCE_INDEX_FACT_MAX_ITEMS
            || self.item_ids.windows(2).any(|pair| pair[0] >= pair[1])
            || self.targets.is_empty()
            || self.targets.len() > RESOURCE_INDEX_FACT_MAX_ENTRIES
            || self.targets.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(ContractValidationError::new(
                "review_refill.audit",
                "contains an invalid identity, digest, item set, target set, or timestamp",
            ));
        }
        for item_id in &self.item_ids {
            validate_identifier("review_refill.audit.item_id", item_id)?;
        }
        for target in &self.targets {
            target.validate()?;
            if target.item_id().is_some_and(|target_item_id| {
                self.item_ids
                    .binary_search_by(|item_id| item_id.as_str().cmp(target_item_id))
                    .is_err()
            }) {
                return Err(ContractValidationError::new(
                    "review_refill.audit.targets",
                    "must address only members of the immutable review unit",
                ));
            }
        }
        Ok(())
    }
}

fn validate_refill_units(
    units: &[ResourceIndexReviewRefillUnitRef],
) -> Result<(), ContractValidationError> {
    if units.is_empty() || units.len() > RESOURCE_INDEX_FACT_MAX_REVIEW_UNITS {
        return Err(ContractValidationError::new(
            "review_refill.units",
            "must contain a bounded non-empty review-unit list",
        ));
    }
    let mut seen = BTreeSet::new();
    for unit in units {
        unit.validate()?;
        if !seen.insert((unit.entry_id.as_str(), unit.unit_id.as_str())) {
            return Err(ContractValidationError::new(
                "review_refill.units",
                "must not contain duplicate queue identities",
            ));
        }
    }
    Ok(())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .as_bytes()
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(entry_id: &str, unit_id: &str, digest: char) -> ResourceIndexReviewRefillUnitRef {
        ResourceIndexReviewRefillUnitRef {
            entry_id: entry_id.to_owned(),
            unit_id: unit_id.to_owned(),
            payload_sha256: digest.to_string().repeat(64),
        }
    }

    fn unit_result(
        unit: ResourceIndexReviewRefillUnitRef,
        outcome: ResourceIndexReviewRefillUnitOutcome,
        attempted: bool,
        payload_replaced: bool,
        resolved_target_count: u64,
        unresolved_target_count: u64,
        diagnostic_code: &str,
    ) -> ResourceIndexReviewRefillUnitResult {
        ResourceIndexReviewRefillUnitResult {
            unit,
            outcome,
            attempted,
            payload_replaced,
            target_count: resolved_target_count + unresolved_target_count,
            resolved_target_count,
            unresolved_target_count,
            diagnostic_code: diagnostic_code.to_owned(),
        }
    }

    #[test]
    fn refill_completion_is_bound_to_every_requested_queue_identity() {
        let request = ResourceIndexReviewRefillRequest {
            units: vec![
                unit("entry-1", "unit-1", 'a'),
                unit("entry-1", "unit-2", 'b'),
            ],
        };
        request.validate().expect("valid request");
        let result = ResourceIndexReviewRefillResult::from_unit_results(
            "review-refill-1".to_owned(),
            &request,
            vec![
                unit_result(
                    request.units[0].clone(),
                    ResourceIndexReviewRefillUnitOutcome::Succeeded,
                    true,
                    true,
                    2,
                    1,
                    "resource.index_review_refill.completed_review_required",
                ),
                unit_result(
                    request.units[1].clone(),
                    ResourceIndexReviewRefillUnitOutcome::Failed,
                    true,
                    false,
                    0,
                    4,
                    "resource.index_review_refill.execution_failed",
                ),
            ],
        )
        .expect("truthful completion");
        assert_eq!(result.summary.requested_unit_count, 2);
        assert_eq!(result.summary.attempted_unit_count, 2);
        assert_eq!(result.summary.succeeded_unit_count, 1);
        assert_eq!(result.summary.updated_unit_count, 1);
        assert_eq!(result.summary.improved_unit_count, 1);
        assert_eq!(result.summary.unresolved_unit_count, 2);
        assert_eq!(result.summary.failed_unit_count, 1);
        assert_eq!(result.summary.cancelled_unit_count, 0);
        assert_eq!(result.summary.resolved_target_count, 2);
        assert_eq!(result.summary.unresolved_target_count, 5);
        result.validate(&request).expect("exact completion");
    }

    #[test]
    fn refill_request_rejects_duplicates_and_non_digests() {
        let duplicate = unit("entry-1", "unit-1", 'a');
        assert!(
            ResourceIndexReviewRefillRequest {
                units: vec![duplicate.clone(), duplicate],
            }
            .validate()
            .is_err()
        );
        assert!(
            ResourceIndexReviewRefillRequest {
                units: vec![ResourceIndexReviewRefillUnitRef {
                    entry_id: "entry-1".to_owned(),
                    unit_id: "unit-1".to_owned(),
                    payload_sha256: "A".repeat(64),
                }],
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn refill_completion_rejects_false_success_and_tampered_statistics() {
        let request = ResourceIndexReviewRefillRequest {
            units: vec![unit("entry-1", "unit-1", 'a')],
        };
        assert!(
            ResourceIndexReviewRefillResult::from_unit_results(
                "review-refill-1".to_owned(),
                &request,
                vec![unit_result(
                    request.units[0].clone(),
                    ResourceIndexReviewRefillUnitOutcome::Succeeded,
                    true,
                    false,
                    1,
                    0,
                    "resource.index_review_refill.completed",
                )],
            )
            .is_err(),
            "a successful attempted unit cannot claim that no payload was written"
        );

        let mut result = ResourceIndexReviewRefillResult::from_unit_results(
            "review-refill-1".to_owned(),
            &request,
            vec![unit_result(
                request.units[0].clone(),
                ResourceIndexReviewRefillUnitOutcome::Failed,
                true,
                false,
                0,
                1,
                "resource.index_review_refill.execution_failed",
            )],
        )
        .expect("truthful failed completion");
        result.summary.succeeded_unit_count = 1;
        assert!(
            result.validate(&request).is_err(),
            "summary counts cannot turn a failed unit into a success"
        );
    }

    #[test]
    fn refill_cancel_reports_local_terminal_separately_from_external_cleanup() {
        let inferred = ResourceIndexReviewRefillCancelRequest { refill_id: None };
        inferred.validate().expect("infer the one active refill");
        ResourceIndexReviewRefillCancelResult {
            refill_id: "review-refill-1".to_owned(),
            cancelled_unit_count: 1,
            resources_released: true,
            diagnostic_code: "resource.index_review_refill_cancelled_resources_released".to_owned(),
        }
        .validate(&inferred)
        .expect("confirmed provider release");

        let exact = ResourceIndexReviewRefillCancelRequest {
            refill_id: Some("review-refill-1".to_owned()),
        };
        assert!(
            ResourceIndexReviewRefillCancelResult {
                refill_id: "review-refill-2".to_owned(),
                cancelled_unit_count: 1,
                resources_released: true,
                diagnostic_code: "resource.index_review_refill_cancelled_resources_released"
                    .to_owned(),
            }
            .validate(&exact)
            .is_err(),
            "a cancellation receipt cannot acknowledge another refill"
        );
        ResourceIndexReviewRefillCancelResult {
            refill_id: "review-refill-1".to_owned(),
            cancelled_unit_count: 1,
            resources_released: false,
            diagnostic_code: "resource.index_review_refill_cancelled_cleanup_unconfirmed"
                .to_owned(),
        }
        .validate(&exact)
        .expect("local cancellation remains terminal when external cleanup is unconfirmed");
    }

    #[test]
    fn refill_audit_binds_a_distinct_run_to_one_immutable_unit() {
        let audit = ResourceIndexReviewRefillAuditEntry {
            refill_run_id: "refill-run-1".to_owned(),
            unit_id: "unit-1".to_owned(),
            origin_run_id: "origin-run-1".to_owned(),
            input_payload_sha256: "a".repeat(64),
            source_fingerprint_sha256: "b".repeat(64),
            item_ids: vec!["item-1".to_owned()],
            targets: vec![
                ResourceIndexReviewRefillTarget::Field {
                    item_id: None,
                    field_id: "fact.package_note".to_owned(),
                },
                ResourceIndexReviewRefillTarget::Field {
                    item_id: Some("item-1".to_owned()),
                    field_id: "fact.title".to_owned(),
                },
                ResourceIndexReviewRefillTarget::Classification {
                    item_id: "item-1".to_owned(),
                },
            ],
            completed_at_unix_ms: 20,
        };
        audit.validate().expect("valid refill lineage");

        let mut forged = audit.clone();
        forged.refill_run_id = forged.origin_run_id.clone();
        assert!(forged.validate().is_err());

        let mut outside_unit = audit;
        outside_unit.targets[1] = ResourceIndexReviewRefillTarget::Field {
            item_id: Some("item-2".to_owned()),
            field_id: "fact.title".to_owned(),
        };
        assert!(outside_unit.validate().is_err());
    }
}
