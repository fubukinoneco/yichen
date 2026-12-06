//! Read-only review projection for the direct Stage 1 A/B/C workflow.
//!
//! The projection intentionally keeps the pending B candidate columns and C
//! verification columns separate.  Human review must choose a final value;
//! no view builder is allowed to silently merge an automatic candidate with a
//! verification suggestion.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_stage1_pending::validate_sha256;
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, ResourceIndexClassificationDefinition,
    ResourceIndexPipelineFieldContract, ResourceStage1FactSource, ResourceStage1OperatorDecision,
    ResourceStage1PendingFactField, ResourceStage1PendingFactTarget, ResourceStage1PendingResource,
    ResourceStage1ReviewAtomicity, validate_resource_index_classification_definitions,
};

pub const RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID: &str =
    "yichen.resource.stage1_direct_review";
pub const RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE1_STRUCTURE_REVIEW_PROJECTION_SCHEMA_ID: &str =
    "yichen.resource.stage1_direct_structure_review";
pub const RESOURCE_STAGE1_STRUCTURE_REVIEW_PROJECTION_SCHEMA_VERSION: u16 = 1;

/// Immutable review-time schema captured by the Stage 1 session.  It is not
/// read from today's mutable Resource Manager settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ReviewFrozenSchemaView {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scheme_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub classification_catalog_generation: u64,
    pub field_catalog_sha256: String,
    pub classification_catalog_sha256: String,
    pub field_contracts: Vec<ResourceIndexPipelineFieldContract>,
    pub classification_definitions: Vec<ResourceIndexClassificationDefinition>,
}

/// The B/C shared target row and all of its field rows.  `target` preserves
/// B's `identity_candidate`/`classification_id` independently from C's
/// `*_verification_*` columns.  Every field likewise retains its
/// `candidate_*` and `verification_*` columns without choosing between them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ReviewFactView {
    pub target: ResourceStage1PendingFactTarget,
    pub fields: Vec<ResourceStage1PendingFactField>,
}

/// One reviewable current-draft target.  `boundary` is the confirmed A row;
/// `fact` contains the independent B and C pending columns for that target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ReviewUnitView {
    pub boundary: ResourceStage1PendingResource,
    pub fact: ResourceStage1ReviewFactView,
    /// Queue/CAS fence supplied only by the Resource Manager review service.
    /// Pure pending-row projections intentionally leave it absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_binding: Option<ResourceStage1ReviewQueueBinding>,
    /// Last valid non-terminal operator draft, restored when review is reopened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_decision: Option<ResourceStage1OperatorDecision>,
}

/// Exact pending-queue identity for one direct Stage 1 review unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ReviewQueueBinding {
    pub entry_id: String,
    pub unit_id: String,
    pub payload_sha256: String,
    pub automatic_payload_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub operator_revision: u64,
}

/// One closed human decision bound to the exact direct pending queue row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ReviewUnitSaveDecision {
    pub entry_id: String,
    pub unit_id: String,
    pub payload_sha256: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub target_id: String,
    pub decision: ResourceStage1OperatorDecision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage1AcceptedFieldStatus {
    Value,
    NotAvailable,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1AcceptedField {
    pub field_id: String,
    pub status: ResourceStage1AcceptedFieldStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub value: Option<Value>,
    pub provenance: Vec<ResourceStage1FactSource>,
    pub human_decision_ref: Option<String>,
}

/// Immutable normalized record produced only after a closed human decision
/// passes the frozen Stage 1 review gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1AcceptedReviewRecord {
    pub record_id: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    pub stage_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_draft_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_source_revision: u64,
    pub source_fence_sha256: String,
    pub automatic_payload_sha256: String,
    pub schema_manifest_sha256: String,
    pub canonical_content_sha256: String,
    pub boundary: ResourceStage1PendingResource,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub identity: Value,
    pub identity_provenance: Vec<ResourceStage1FactSource>,
    pub identity_human_decision_ref: Option<String>,
    pub classification_id: String,
    pub classification_provenance: Vec<ResourceStage1FactSource>,
    pub classification_human_decision_ref: Option<String>,
    pub fields: Vec<ResourceStage1AcceptedField>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reviewed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1AcceptedReviewPayload {
    pub reviewed_record_sha256: String,
    pub record: ResourceStage1AcceptedReviewRecord,
    pub operator_decision: ResourceStage1OperatorDecision,
}

/// Stable Stage 1-specific review input.  This is deliberately separate from
/// the legacy `ResourceIndexReviewUnitView::Fact` payload, which represents a
/// different automatic snapshot protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1ReviewProjection {
    pub schema_id: String,
    pub schema_version: u16,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_draft_revision: u64,
    pub review_atomicity: ResourceStage1ReviewAtomicity,
    pub frozen_schema: ResourceStage1ReviewFrozenSchemaView,
    pub units: Vec<ResourceStage1ReviewUnitView>,
}

/// One complete A-stage structure draft awaiting a closed human decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage1StructureReviewProjection {
    pub schema_id: String,
    pub schema_version: u16,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_draft_revision: u64,
    pub source_fence_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub frozen_itemization_policy: Value,
    pub candidates: Vec<ResourceStage1PendingResource>,
    /// Host-resolved item boundary paths from the current Boundary proposal.
    /// They are suggestions for the complete directory checkbox view only;
    /// formal structure authority remains with the user's later selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub proposed_boundary_paths: Option<Vec<String>>,
    pub review_binding: ResourceStage1ReviewQueueBinding,
    /// Last valid non-terminal operator draft, restored when review is reopened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_decision: Option<ResourceStage1OperatorDecision>,
}

impl ResourceStage1ReviewFrozenSchemaView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.scheme_revision == 0 || self.classification_catalog_generation == 0 {
            return Err(invalid(
                "resource_stage1_review_frozen_schema",
                "contains an invalid frozen catalog revision",
            ));
        }
        validate_sha256(
            "resource_stage1_review_frozen_schema.field_catalog_sha256",
            &self.field_catalog_sha256,
        )?;
        validate_sha256(
            "resource_stage1_review_frozen_schema.classification_catalog_sha256",
            &self.classification_catalog_sha256,
        )?;
        let mut field_ids = BTreeSet::new();
        for field in &self.field_contracts {
            field.validate()?;
            if !field_ids.insert(field.field_id.as_str()) {
                return Err(invalid(
                    "resource_stage1_review_frozen_schema.field_contracts",
                    "must not repeat a field ID",
                ));
            }
        }
        validate_resource_index_classification_definitions(&self.classification_definitions)
    }
}

impl ResourceStage1ReviewFactView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.target.validate()?;
        let mut field_ids = BTreeSet::new();
        let mut previous = None;
        for field in &self.fields {
            field.validate()?;
            if field.session_id != self.target.session_id
                || field.generation != self.target.generation
                || field.target_id != self.target.target_id
            {
                return Err(invalid(
                    "resource_stage1_review_fact.fields",
                    "must belong to the displayed target",
                ));
            }
            if previous.is_some_and(|last: &str| last >= field.field_id.as_str())
                || !field_ids.insert(field.field_id.as_str())
            {
                return Err(invalid(
                    "resource_stage1_review_fact.fields",
                    "must use unique field IDs in ascending order",
                ));
            }
            previous = Some(field.field_id.as_str());
        }
        Ok(())
    }
}

impl ResourceStage1ReviewQueueBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage1_review_queue_binding.entry_id",
            &self.entry_id,
        )?;
        validate_identifier(
            "resource_stage1_review_queue_binding.unit_id",
            &self.unit_id,
        )?;
        validate_sha256(
            "resource_stage1_review_queue_binding.payload_sha256",
            &self.payload_sha256,
        )?;
        validate_sha256(
            "resource_stage1_review_queue_binding.automatic_payload_sha256",
            &self.automatic_payload_sha256,
        )?;
        if self.operator_revision == 0 {
            return Err(invalid(
                "resource_stage1_review_queue_binding.operator_revision",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1ReviewUnitSaveDecision {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_review_save.entry_id", &self.entry_id)?;
        validate_identifier("resource_stage1_review_save.unit_id", &self.unit_id)?;
        validate_identifier("resource_stage1_review_save.session_id", &self.session_id)?;
        validate_identifier("resource_stage1_review_save.target_id", &self.target_id)?;
        validate_sha256(
            "resource_stage1_review_save.payload_sha256",
            &self.payload_sha256,
        )?;
        if self.generation == 0 {
            return Err(invalid(
                "resource_stage1_review_save.generation",
                "must be positive",
            ));
        }
        self.decision.validate()
    }
}

impl ResourceStage1AcceptedField {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_accepted_field.field_id", &self.field_id)?;
        if matches!(self.status, ResourceStage1AcceptedFieldStatus::Value) != self.value.is_some() {
            return Err(invalid(
                "resource_stage1_accepted_field.value",
                "must exist exactly for value status",
            ));
        }
        for source in &self.provenance {
            source.validate()?;
        }
        if self.human_decision_ref.as_deref().is_some_and(|value| {
            validate_identifier("resource_stage1_accepted_field.human_decision_ref", value).is_err()
        }) {
            return Err(invalid(
                "resource_stage1_accepted_field.human_decision_ref",
                "must be a valid identifier",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1AcceptedReviewRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage1_accepted_record.record_id", &self.record_id)?;
        validate_identifier(
            "resource_stage1_accepted_record.session_id",
            &self.session_id,
        )?;
        validate_identifier("resource_stage1_accepted_record.item_id", &self.item_id)?;
        validate_identifier("resource_stage1_accepted_record.stage_id", &self.stage_id)?;
        validate_identifier(
            "resource_stage1_accepted_record.classification_id",
            &self.classification_id,
        )?;
        for (field, digest) in [
            ("source_fence_sha256", &self.source_fence_sha256),
            ("automatic_payload_sha256", &self.automatic_payload_sha256),
            ("schema_manifest_sha256", &self.schema_manifest_sha256),
            ("canonical_content_sha256", &self.canonical_content_sha256),
        ] {
            validate_sha256("resource_stage1_accepted_record.digest", digest).map_err(|_| {
                invalid(
                    "resource_stage1_accepted_record.digest",
                    match field {
                        "source_fence_sha256" => "contains an invalid source digest",
                        "automatic_payload_sha256" => {
                            "contains an invalid automatic payload digest"
                        }
                        "schema_manifest_sha256" => "contains an invalid schema manifest digest",
                        _ => "contains an invalid canonical content digest",
                    },
                )
            })?;
        }
        if self.generation == 0
            || self.resource_id == 0
            || self.publication_revision == 0
            || self.source_draft_revision == 0
            || self.expected_source_revision == 0
            || self.reviewed_at_unix_ms == 0
            || !self.identity.is_object()
            || (self.fields.is_empty()
                && self.boundary.target_kind
                    != crate::ResourceStage1PendingResourceTargetKind::Package)
        {
            return Err(invalid(
                "resource_stage1_accepted_record",
                "contains invalid identities, revisions, or normalized fields",
            ));
        }
        self.boundary.validate()?;
        if self.boundary.version_state
            != crate::ResourceStage1PendingResourceVersionState::Confirmed
        {
            return Err(invalid(
                "resource_stage1_accepted_record.boundary.version_state",
                "must be confirmed before an accepted review record is created",
            ));
        }
        if self.boundary.session_id != self.session_id
            || self.boundary.generation != self.generation
            || self.boundary.candidate_id != self.item_id
            || self.boundary.draft_revision != self.source_draft_revision
            || self.boundary.source_fence_sha256 != self.source_fence_sha256
        {
            return Err(invalid(
                "resource_stage1_accepted_record.boundary",
                "must freeze the reviewed current-draft boundary row",
            ));
        }
        for source in self
            .identity_provenance
            .iter()
            .chain(&self.classification_provenance)
        {
            source.validate()?;
        }
        for reference in [
            self.identity_human_decision_ref.as_deref(),
            self.classification_human_decision_ref.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_identifier(
                "resource_stage1_accepted_record.human_decision_ref",
                reference,
            )?;
        }
        let mut previous = None;
        for field in &self.fields {
            field.validate()?;
            if previous.is_some_and(|last: &str| last >= field.field_id.as_str()) {
                return Err(invalid(
                    "resource_stage1_accepted_record.fields",
                    "must be unique and ordered",
                ));
            }
            previous = Some(field.field_id.as_str());
        }
        Ok(())
    }
}

impl ResourceStage1AcceptedReviewPayload {
    pub fn canonical_reviewed_record_sha256(
        record: &ResourceStage1AcceptedReviewRecord,
        operator_decision: &ResourceStage1OperatorDecision,
    ) -> Result<String, ContractValidationError> {
        let mut digest_decision = operator_decision.clone();
        let ResourceStage1OperatorDecision::Fact {
            reviewed_record_sha256,
            ..
        } = &mut digest_decision
        else {
            return Err(invalid(
                "resource_stage1_accepted_payload.operator_decision",
                "must be a fact decision",
            ));
        };
        *reviewed_record_sha256 = None;
        let bytes = serde_json::to_vec(&(record, digest_decision)).map_err(|_| {
            invalid(
                "resource_stage1_accepted_payload",
                "cannot serialize its canonical digest input",
            )
        })?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_sha256(
            "resource_stage1_accepted_payload.reviewed_record_sha256",
            &self.reviewed_record_sha256,
        )?;
        self.record.validate()?;
        self.operator_decision.validate()?;
        let ResourceStage1OperatorDecision::Fact {
            confirmed_draft_revision,
            operator_revision,
            reviewed_record_sha256,
            ..
        } = &self.operator_decision
        else {
            return Err(invalid(
                "resource_stage1_accepted_payload.operator_decision",
                "must be a fact decision",
            ));
        };
        if *confirmed_draft_revision != self.record.source_draft_revision
            || *operator_revision != self.record.publication_revision
            || reviewed_record_sha256.as_deref() != Some(self.reviewed_record_sha256.as_str())
            || Self::canonical_reviewed_record_sha256(&self.record, &self.operator_decision)?
                != self.reviewed_record_sha256
        {
            return Err(invalid(
                "resource_stage1_accepted_payload.reviewed_record_sha256",
                "does not bind the accepted record and normalized operator decision",
            ));
        }
        Ok(())
    }
}

impl ResourceStage1ReviewProjection {
    #[must_use]
    pub fn new(
        session_id: String,
        generation: u64,
        source_draft_revision: u64,
        review_atomicity: ResourceStage1ReviewAtomicity,
        frozen_schema: ResourceStage1ReviewFrozenSchemaView,
        units: Vec<ResourceStage1ReviewUnitView>,
    ) -> Self {
        Self {
            schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION,
            session_id,
            generation,
            source_draft_revision,
            review_atomicity,
            frozen_schema,
            units,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID
            || self.schema_version != RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION
        {
            return Err(invalid(
                "resource_stage1_review_projection",
                "uses an unsupported schema",
            ));
        }
        validate_identifier(
            "resource_stage1_review_projection.session_id",
            &self.session_id,
        )?;
        if self.generation == 0 || self.source_draft_revision == 0 || self.units.is_empty() {
            return Err(invalid(
                "resource_stage1_review_projection",
                "requires a current generation, draft, and review unit",
            ));
        }
        self.frozen_schema.validate()?;
        let mut candidate_ids = BTreeSet::new();
        let mut previous = None;
        for unit in &self.units {
            unit.boundary.validate()?;
            unit.fact.validate()?;
            if let Some(binding) = &unit.review_binding {
                binding.validate()?;
            }
            if let Some(saved) = &unit.saved_decision {
                let Some(binding) = &unit.review_binding else {
                    return Err(invalid(
                        "resource_stage1_review_projection.units.saved_decision",
                        "requires a queue binding",
                    ));
                };
                match saved {
                    ResourceStage1OperatorDecision::Fact {
                        confirmed_draft_revision,
                        operator_revision,
                        reviewed_record_sha256,
                        ..
                    } if *confirmed_draft_revision == self.source_draft_revision
                        && operator_revision.checked_add(1) == Some(binding.operator_revision)
                        && reviewed_record_sha256.is_none() => {}
                    _ => {
                        return Err(invalid(
                            "resource_stage1_review_projection.units.saved_decision",
                            "must be a non-terminal fact decision for the bound draft and revision",
                        ));
                    }
                }
            }
            if unit.boundary.session_id != self.session_id
                || unit.boundary.generation != self.generation
                || unit.boundary.draft_revision != self.source_draft_revision
                || unit.fact.target.session_id != self.session_id
                || unit.fact.target.generation != self.generation
                || unit.fact.target.source_draft_revision != self.source_draft_revision
                || unit.boundary.candidate_id != unit.fact.target.target_id
                || unit.boundary.target_kind != unit.fact.target.target_kind
            {
                return Err(invalid(
                    "resource_stage1_review_projection.units",
                    "must pair one current boundary row with its fact target",
                ));
            }
            if previous.is_some_and(|last: &str| last >= unit.boundary.candidate_id.as_str())
                || !candidate_ids.insert(unit.boundary.candidate_id.as_str())
            {
                return Err(invalid(
                    "resource_stage1_review_projection.units",
                    "must use unique target IDs in ascending order",
                ));
            }
            previous = Some(unit.boundary.candidate_id.as_str());
        }
        Ok(())
    }
}

impl ResourceStage1StructureReviewProjection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_STAGE1_STRUCTURE_REVIEW_PROJECTION_SCHEMA_ID
            || self.schema_version != RESOURCE_STAGE1_STRUCTURE_REVIEW_PROJECTION_SCHEMA_VERSION
            || self.generation == 0
            || self.source_draft_revision == 0
            || self.candidates.is_empty()
            || !self.frozen_itemization_policy.is_object()
        {
            return Err(invalid(
                "resource_stage1_structure_review_projection",
                "contains an invalid schema, revision, policy, or empty draft",
            ));
        }
        validate_identifier(
            "resource_stage1_structure_review_projection.session_id",
            &self.session_id,
        )?;
        validate_sha256(
            "resource_stage1_structure_review_projection.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        self.review_binding.validate()?;
        if let Some(saved) = &self.saved_decision {
            match saved {
                ResourceStage1OperatorDecision::Structure {
                    source_draft_revision,
                    operator_revision,
                    ..
                } if *source_draft_revision == self.source_draft_revision
                    && operator_revision.checked_add(1)
                        == Some(self.review_binding.operator_revision) => {}
                _ => {
                    return Err(invalid(
                        "resource_stage1_structure_review_projection.saved_decision",
                        "must be a structure decision for the bound draft and revision",
                    ));
                }
            }
        }
        let mut previous = None;
        for candidate in &self.candidates {
            candidate.validate()?;
            if candidate.session_id != self.session_id
                || candidate.generation != self.generation
                || candidate.draft_revision != self.source_draft_revision
                || candidate.source_fence_sha256 != self.source_fence_sha256
                || previous.is_some_and(|last: &str| last >= candidate.candidate_id.as_str())
            {
                return Err(invalid(
                    "resource_stage1_structure_review_projection.candidates",
                    "must contain one ordered current structure-review draft",
                ));
            }
            previous = Some(candidate.candidate_id.as_str());
        }
        if let Some(proposed_boundary_paths) = &self.proposed_boundary_paths {
            let mut previous_path = None;
            for path in proposed_boundary_paths {
                if path.is_empty()
                    || path == "."
                    || path.len() > 4_096
                    || path.starts_with('/')
                    || path.contains('\\')
                    || path
                        .split('/')
                        .any(|part| part.is_empty() || part == "." || part == "..")
                    || previous_path.is_some_and(|last: &str| last >= path.as_str())
                {
                    return Err(invalid(
                        "resource_stage1_structure_review_projection.proposed_boundary_paths",
                        "must contain ordered safe relative item boundary paths",
                    ));
                }
                previous_path = Some(path.as_str());
            }
        }
        Ok(())
    }
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn accepted_record() -> ResourceStage1AcceptedReviewRecord {
        ResourceStage1AcceptedReviewRecord {
            record_id: "record-1".to_owned(),
            session_id: "session-1".to_owned(),
            generation: 1,
            resource_id: 1,
            item_id: "item-1".to_owned(),
            stage_id: "stage-1".to_owned(),
            publication_revision: 1,
            source_draft_revision: 1,
            expected_source_revision: 1,
            source_fence_sha256: DIGEST.to_owned(),
            automatic_payload_sha256: DIGEST.to_owned(),
            schema_manifest_sha256: DIGEST.to_owned(),
            canonical_content_sha256: DIGEST.to_owned(),
            boundary: ResourceStage1PendingResource {
                session_id: "session-1".to_owned(),
                generation: 1,
                candidate_id: "item-1".to_owned(),
                draft_revision: 1,
                version_state: crate::ResourceStage1PendingResourceVersionState::Confirmed,
                target_kind: crate::ResourceStage1PendingResourceTargetKind::Package,
                parent_candidate_id: None,
                mechanical_label: "Package root".to_owned(),
                relation: crate::ResourceStage1PendingResourceRelation::Standalone,
                containing_group: None,
                source_node_refs: vec!["node-root".to_owned()],
                component_refs: Vec::new(),
                attachment_refs: Vec::new(),
                excluded_refs: Vec::new(),
                snapshot_selectors: Vec::new(),
                boundary_state: crate::ResourceStage1BoundaryState::Ready,
                boundary_note: None,
                source_fence_sha256: DIGEST.to_owned(),
                schema_id: "resource.stage1.boundary".to_owned(),
                schema_version: 1,
                writer_run_id: "run-1".to_owned(),
                writer_revision: 1,
                row_sha256: DIGEST.to_owned(),
            },
            identity: json!({"name": "Example"}),
            identity_provenance: Vec::new(),
            identity_human_decision_ref: None,
            classification_id: "resource.game".to_owned(),
            classification_provenance: Vec::new(),
            classification_human_decision_ref: None,
            fields: vec![ResourceStage1AcceptedField {
                field_id: "standard_name".to_owned(),
                status: ResourceStage1AcceptedFieldStatus::Value,
                value: Some(json!("Example")),
                provenance: Vec::new(),
                human_decision_ref: None,
            }],
            reviewed_at_unix_ms: 1,
        }
    }

    #[test]
    fn accepted_record_requires_a_confirmed_boundary() {
        let mut record = accepted_record();
        record.validate().expect("confirmed boundary is valid");

        record.boundary.version_state =
            crate::ResourceStage1PendingResourceVersionState::AgentFinalized;
        assert_eq!(
            record
                .validate()
                .expect_err("unconfirmed boundary must not be accepted")
                .field(),
            "resource_stage1_accepted_record.boundary.version_state"
        );
    }

    #[test]
    fn accepted_package_may_have_no_normalized_fields_but_an_item_may_not() {
        let mut package = accepted_record();
        package.fields.clear();
        package
            .validate()
            .expect("a package can legitimately have only identity and classification");

        let mut item = package;
        item.boundary.target_kind = crate::ResourceStage1PendingResourceTargetKind::Item;
        item.boundary.parent_candidate_id = Some("package-1".to_owned());
        item.boundary.relation = crate::ResourceStage1PendingResourceRelation::Primary;
        assert_eq!(
            item.validate()
                .expect_err("an item accepted record still requires normalized fields")
                .field(),
            "resource_stage1_accepted_record"
        );
    }
}
