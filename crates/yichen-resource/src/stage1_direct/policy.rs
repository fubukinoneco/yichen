//! Frozen Stage 1 field applicability.
//!
//! New Stage 1 sessions use one classification-independent fact sheet. The
//! frozen plan mapping remains readable for historical sessions, but dynamic
//! classification no longer selects a different set of fact fields.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceIndexClassificationDefinition, ResourceIndexPipelineFieldContract,
    ResourceIndexPipelineFieldScope, ResourceStage1PendingFactTarget,
    ResourceStage1PendingResourceTargetKind, ResourceStage1ResearchStatus, ResourceStage1Session,
};

use super::errors::{Stage1DirectError, Stage1DirectErrorKind, error_at};
use super::workflow_definition::{
    RESOURCE_STAGE1_DIRECT_FIELD_APPLICABILITY_SCHEMA_ID,
    RESOURCE_STAGE1_DIRECT_FROZEN_POLICY_SCHEMA_ID, Stage1DirectFrozenSessionPolicy,
};

pub type Stage1ResearchTargetKind = ResourceStage1PendingResourceTargetKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1FieldScopeSource {
    FrozenContract,
    /// Compatibility adapter for scheme custom fields whose historical scope
    /// cannot be trusted.  The explicit policy provenance, never an empty or
    /// malformed new contract, grants package+item applicability.
    LegacyUnscoped,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage1FrozenFieldProvenance {
    RootPlan {
        pipeline_id: String,
        pipeline_version: u16,
        plan_hash: String,
        classification_id: String,
    },
    ItemPlan {
        pipeline_id: String,
        pipeline_version: u16,
        plan_hash: String,
        classification_id: String,
    },
    LegacyUnscoped {
        provenance: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1FrozenField {
    pub field: ResourceIndexPipelineFieldContract,
    pub scope_source: Stage1FieldScopeSource,
    pub provenance: Vec<Stage1FrozenFieldProvenance>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1FrozenFieldCatalog {
    fields: Vec<Stage1FrozenField>,
    root_field_ids: BTreeSet<String>,
    item_field_ids: BTreeMap<String, BTreeSet<String>>,
    legacy_unscoped_field_ids: BTreeSet<String>,
    root_classification: ResourceIndexClassificationDefinition,
    item_classifications: Vec<ResourceIndexClassificationDefinition>,
}

impl Stage1FrozenFieldCatalog {
    /// Parses the V2 applicability policy frozen in the session.  A V1 policy
    /// intentionally fails closed for new execution because its flat field
    /// list cannot recover classification provenance without guessing.
    pub fn from_session(session: &ResourceStage1Session) -> Result<Self, Stage1DirectError> {
        let policy = serde_json::from_value::<Stage1DirectFrozenSessionPolicy>(
            session.itemization_policy.clone(),
        )
        .map_err(|_| error_at(Stage1DirectErrorKind::InvalidPolicy, "itemization_policy"))?;
        if policy.schema_id != RESOURCE_STAGE1_DIRECT_FROZEN_POLICY_SCHEMA_ID
            || policy.strategy != "boundary_agent_owned"
            || policy.boundary_relative_path != "."
            || policy.field_applicability.schema_id
                != RESOURCE_STAGE1_DIRECT_FIELD_APPLICABILITY_SCHEMA_ID
            || policy.field_applicability.legacy_unscoped.provenance != "scheme.custom_fields"
        {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidPolicy,
                "itemization_policy.schema_id",
            ));
        }
        let encoded = serde_json::to_vec(&session.field_catalog)
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidPolicy, "field_catalog"))?;
        if format!("{:x}", Sha256::digest(encoded)) != session.field_catalog_sha256 {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidPolicy,
                "field_catalog_sha256",
            ));
        }

        let definition_ids = session
            .classification_definitions
            .iter()
            .map(|definition| definition.classification_id.as_str())
            .collect::<BTreeSet<_>>();
        let mut item_classifications = session.classification_definitions.clone();
        item_classifications
            .sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
        let mut contracts = BTreeMap::new();
        for (index, field) in session.field_catalog.iter().enumerate() {
            field.validate().map_err(|_| {
                error_at(
                    Stage1DirectErrorKind::InvalidPolicy,
                    format!("field_catalog[{index}]"),
                )
            })?;
            if contracts
                .insert(field.field_id.clone(), field.clone())
                .is_some()
            {
                return Err(error_at(
                    Stage1DirectErrorKind::InvalidPolicy,
                    format!("field_catalog[{index}].field_id"),
                ));
            }
        }
        if contracts.is_empty() {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidPolicy,
                "field_catalog",
            ));
        }

        let root = &policy.field_applicability.root_plan;
        validate_plan_binding(root, "field_applicability.root_plan")?;
        let root_field_ids = validate_field_ids(
            &root.field_ids,
            &contracts,
            ResourceIndexPipelineFieldScope::ResourcePackage,
            "field_applicability.root_plan.field_ids",
        )?;

        let mut item_field_ids = BTreeMap::new();
        for (index, plan) in policy.field_applicability.item_plans.iter().enumerate() {
            validate_plan_binding(plan, "field_applicability.item_plans")?;
            if !definition_ids.contains(plan.classification_id.as_str()) {
                return Err(error_at(
                    Stage1DirectErrorKind::InvalidPolicy,
                    format!("field_applicability.item_plans[{index}].classification_id"),
                ));
            }
            let ids = validate_field_ids(
                &plan.field_ids,
                &contracts,
                ResourceIndexPipelineFieldScope::ResourceItem,
                "field_applicability.item_plans.field_ids",
            )?;
            if item_field_ids
                .insert(plan.classification_id.clone(), ids)
                .is_some()
            {
                return Err(error_at(
                    Stage1DirectErrorKind::InvalidPolicy,
                    "field_applicability.item_plans.classification_id",
                ));
            }
        }

        let legacy_unscoped_field_ids = validate_unscoped_field_ids(
            &policy.field_applicability.legacy_unscoped.field_ids,
            &contracts,
        )?;
        let mut provenance = BTreeMap::<String, BTreeSet<Stage1FrozenFieldProvenance>>::new();
        for field_id in &root_field_ids {
            provenance.entry(field_id.clone()).or_default().insert(
                Stage1FrozenFieldProvenance::RootPlan {
                    pipeline_id: root.pipeline_id.clone(),
                    pipeline_version: root.pipeline_version,
                    plan_hash: root.plan_hash.clone(),
                    classification_id: root.classification_id.clone(),
                },
            );
        }
        for plan in &policy.field_applicability.item_plans {
            for field_id in &plan.field_ids {
                provenance.entry(field_id.clone()).or_default().insert(
                    Stage1FrozenFieldProvenance::ItemPlan {
                        pipeline_id: plan.pipeline_id.clone(),
                        pipeline_version: plan.pipeline_version,
                        plan_hash: plan.plan_hash.clone(),
                        classification_id: plan.classification_id.clone(),
                    },
                );
            }
        }
        for field_id in &legacy_unscoped_field_ids {
            provenance.entry(field_id.clone()).or_default().insert(
                Stage1FrozenFieldProvenance::LegacyUnscoped {
                    provenance: policy
                        .field_applicability
                        .legacy_unscoped
                        .provenance
                        .clone(),
                },
            );
        }
        if provenance.len() != contracts.len() {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidPolicy,
                "field_applicability.unmapped_field",
            ));
        }

        let fields = contracts
            .into_iter()
            .map(|(field_id, field)| {
                let origins = provenance
                    .remove(&field_id)
                    .expect("coverage was checked")
                    .into_iter()
                    .collect::<Vec<_>>();
                let scope_source = if legacy_unscoped_field_ids.contains(&field_id) {
                    Stage1FieldScopeSource::LegacyUnscoped
                } else {
                    Stage1FieldScopeSource::FrozenContract
                };
                Stage1FrozenField {
                    field,
                    scope_source,
                    provenance: origins,
                }
            })
            .collect();
        Ok(Self {
            fields,
            root_field_ids,
            item_field_ids,
            legacy_unscoped_field_ids,
            root_classification: ResourceIndexClassificationDefinition {
                classification_id: root.classification_id.clone(),
                display_name: root.classification_display_name.clone(),
                explanation: root.classification_description.clone(),
            },
            item_classifications,
        })
    }

    #[must_use]
    pub fn fields(&self) -> &[Stage1FrozenField] {
        &self.fields
    }

    /// Returns the unified fact sheet after validating the final dynamic
    /// classification. Classification is a value, not a field switch.
    pub fn fields_for_classification(
        &self,
        target_kind: Stage1ResearchTargetKind,
        classification_id: &str,
    ) -> Result<Vec<&Stage1FrozenField>, Stage1DirectError> {
        if !self.classification_is_allowed(target_kind, classification_id) {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidPolicy,
                "target.classification_id",
            ));
        }
        let selected = match target_kind {
            ResourceStage1PendingResourceTargetKind::Package => &self.root_field_ids,
            ResourceStage1PendingResourceTargetKind::Item => self
                .item_field_ids
                .values()
                .next()
                .unwrap_or(&EMPTY_FIELD_IDS),
        };
        Ok(self
            .fields
            .iter()
            .filter(|field| {
                selected.contains(&field.field.field_id)
                    || self
                        .legacy_unscoped_field_ids
                        .contains(&field.field.field_id)
            })
            .collect())
    }

    /// Returns the same facts before and after classification. This lets the
    /// model research what the resource is first and choose its category last.
    pub fn fields_for_target(
        &self,
        target: &ResourceStage1PendingFactTarget,
    ) -> Result<Vec<&Stage1FrozenField>, Stage1DirectError> {
        if target.research_status == ResourceStage1ResearchStatus::IdentityException {
            return Ok(Vec::new());
        }
        let selected = match target.target_kind {
            ResourceStage1PendingResourceTargetKind::Package => &self.root_field_ids,
            ResourceStage1PendingResourceTargetKind::Item => self
                .item_field_ids
                .values()
                .next()
                .unwrap_or(&EMPTY_FIELD_IDS),
        };
        Ok(self
            .fields
            .iter()
            .filter(|field| {
                selected.contains(&field.field.field_id)
                    || self
                        .legacy_unscoped_field_ids
                        .contains(&field.field.field_id)
            })
            .collect())
    }

    #[must_use]
    pub fn contains(&self, field_id: &str) -> bool {
        self.fields
            .iter()
            .any(|field| field.field.field_id == field_id)
    }

    #[must_use]
    pub fn field(&self, field_id: &str) -> Option<&Stage1FrozenField> {
        self.fields
            .iter()
            .find(|field| field.field.field_id == field_id)
    }

    #[must_use]
    pub fn classification_is_allowed(
        &self,
        target_kind: Stage1ResearchTargetKind,
        classification_id: &str,
    ) -> bool {
        match target_kind {
            ResourceStage1PendingResourceTargetKind::Package => {
                classification_id == self.root_classification.classification_id
            }
            ResourceStage1PendingResourceTargetKind::Item => self
                .item_classifications
                .iter()
                .any(|definition| definition.classification_id == classification_id),
        }
    }

    #[must_use]
    pub fn classification_definitions_for_target(
        &self,
        target_kind: Stage1ResearchTargetKind,
    ) -> Vec<ResourceIndexClassificationDefinition> {
        match target_kind {
            ResourceStage1PendingResourceTargetKind::Package => {
                vec![self.root_classification.clone()]
            }
            ResourceStage1PendingResourceTargetKind::Item => self.item_classifications.clone(),
        }
    }

    #[must_use]
    pub fn root_classification_definition(&self) -> &ResourceIndexClassificationDefinition {
        &self.root_classification
    }
}

static EMPTY_FIELD_IDS: BTreeSet<String> = BTreeSet::new();

fn validate_plan_binding(
    plan: &super::workflow_definition::Stage1DirectFrozenPlanFieldSet,
    path: &'static str,
) -> Result<(), Stage1DirectError> {
    if plan.pipeline_id.trim().is_empty()
        || plan.classification_id.trim().is_empty()
        || plan.classification_display_name.trim().is_empty()
        || plan.classification_description.trim().is_empty()
        || plan.pipeline_version == 0
        || !valid_sha256(&plan.plan_hash)
    {
        return Err(error_at(Stage1DirectErrorKind::InvalidPolicy, path));
    }
    Ok(())
}

fn validate_field_ids(
    field_ids: &[String],
    contracts: &BTreeMap<String, ResourceIndexPipelineFieldContract>,
    expected_scope: ResourceIndexPipelineFieldScope,
    path: &'static str,
) -> Result<BTreeSet<String>, Stage1DirectError> {
    let ids = field_ids.iter().cloned().collect::<BTreeSet<_>>();
    if ids.len() != field_ids.len()
        || field_ids.windows(2).any(|pair| pair[0] >= pair[1])
        || ids.iter().any(|field_id| {
            contracts.get(field_id).is_none_or(|field| {
                field.scope != expected_scope
                    && field.scope != ResourceIndexPipelineFieldScope::Relationship
            })
        })
    {
        return Err(error_at(Stage1DirectErrorKind::InvalidPolicy, path));
    }
    Ok(ids)
}

fn validate_unscoped_field_ids(
    field_ids: &[String],
    contracts: &BTreeMap<String, ResourceIndexPipelineFieldContract>,
) -> Result<BTreeSet<String>, Stage1DirectError> {
    let ids = field_ids.iter().cloned().collect::<BTreeSet<_>>();
    if ids.len() != field_ids.len()
        || field_ids.windows(2).any(|pair| pair[0] >= pair[1])
        || ids.iter().any(|field_id| !contracts.contains_key(field_id))
    {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidPolicy,
            "field_applicability.legacy_unscoped.field_ids",
        ));
    }
    Ok(ids)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK, ResourceIndexPipelineEvidenceRequirement,
        ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldProducer,
        ResourceIndexPipelineFieldValueType, ResourceIndexPipelineUnknownPolicy,
        ResourceStage1ClassificationState,
    };

    use super::*;
    use crate::stage1_direct::test_fixtures;

    fn field(
        id: &str,
        scope: ResourceIndexPipelineFieldScope,
    ) -> ResourceIndexPipelineFieldContract {
        ResourceIndexPipelineFieldContract {
            field_id: id.to_owned(),
            display_name: id.to_owned(),
            explanation: "x".to_owned(),
            filling_requirement: "x".to_owned(),
            value_type: ResourceIndexPipelineFieldValueType::Text,
            cardinality: ResourceIndexPipelineFieldCardinality::Single,
            minimum_values: 0,
            maximum_values: 1,
            json_object_contract: None,
            scope,
            producer: ResourceIndexPipelineFieldProducer::Llm,
            unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
            evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Required,
            index_projection: Default::default(),
            quality_rules: Vec::new(),
            activation_profiles: Vec::new(),
        }
    }

    #[test]
    fn package_has_no_facts_and_all_item_classifications_share_unified_facts() {
        let pipeline = crate::pipeline::resource_index_pipeline_batch_snapshot(
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in snapshot");
        let mut session =
            test_fixtures::session(yichen_contracts::ResourceStage1SessionStage::Research);
        session.field_catalog =
            super::super::workflow_definition::stage1_direct_pipeline_field_catalog(&pipeline, &[])
                .expect("field catalog");
        session.field_catalog_sha256 = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&session.field_catalog).expect("field catalog"))
        );
        session.itemization_policy =
            super::super::workflow_definition::stage1_direct_frozen_session_policy(&pipeline, &[])
                .expect("frozen policy");
        session.classification_definitions = pipeline.classification_definitions.clone();
        let catalog = Stage1FrozenFieldCatalog::from_session(&session).expect("catalog");
        let mut package = test_fixtures::target(
            yichen_contracts::ResourceStage1ResearchStatus::Running,
            yichen_contracts::ResourceStage1VerificationStatus::NotStarted,
        );
        package.target_kind = ResourceStage1PendingResourceTargetKind::Package;
        package.classification_state = ResourceStage1ClassificationState::Known;
        package.classification_id = Some(pipeline.root_plan.classification_id.clone());
        let package_ids = catalog
            .fields_for_target(&package)
            .expect("package fields")
            .into_iter()
            .map(|entry| entry.field.field_id.clone())
            .collect::<BTreeSet<_>>();
        assert!(package_ids.is_empty());
        let left = pipeline
            .item_plans
            .first()
            .expect("first item classification");
        let right = pipeline
            .item_plans
            .get(1)
            .expect("second item classification");
        let mut item = package.clone();
        item.target_kind = ResourceStage1PendingResourceTargetKind::Item;
        item.classification_id = Some(left.classification_id.clone());
        let left_ids = catalog
            .fields_for_target(&item)
            .expect("left item fields")
            .into_iter()
            .map(|entry| entry.field.field_id.clone())
            .collect::<BTreeSet<_>>();
        item.classification_id = Some(right.classification_id.clone());
        let right_ids = catalog
            .fields_for_target(&item)
            .expect("right item fields")
            .into_iter()
            .map(|entry| entry.field.field_id.clone())
            .collect::<BTreeSet<_>>();
        let unified_ids = crate::pipeline::builtin_stage1_identity_field_definitions()
            .into_iter()
            .map(|field| field.field_id)
            .collect::<BTreeSet<_>>();
        assert_eq!(left_ids, unified_ids);
        assert_eq!(right_ids, unified_ids);

        session.field_catalog.push(field(
            "legacy_custom",
            ResourceIndexPipelineFieldScope::ResourceItem,
        ));
        assert!(Stage1FrozenFieldCatalog::from_session(&session).is_err());
    }
}
