//! Backend-authored read-only workflow presentation for Stage 1 settings.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceIndexCustomFieldDefinition, ResourceIndexCustomFieldFormat,
    ResourceIndexPipelineBatchSnapshot, ResourceIndexPipelineCompiledPlan,
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldProducer,
    ResourceIndexPipelineFieldScope, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineUnknownPolicy, ResourceStage1PendingResourceTargetKind,
    Stage1WorkflowPresentation,
};

pub const RESOURCE_STAGE1_DIRECT_ENGINE_ID: &str = "resource.stage1_direct.v1";
pub const RESOURCE_STAGE1_DIRECT_WORKFLOW_REVISION: u64 = 2;
pub const RESOURCE_STAGE1_DIRECT_ITEMIZATION_POLICY_SCHEMA_ID: &str =
    "resource.stage1_direct.itemization_policy.v1";
pub const RESOURCE_STAGE1_DIRECT_FROZEN_POLICY_SCHEMA_ID: &str =
    "resource.stage1_direct.itemization_policy.v2";
pub const RESOURCE_STAGE1_DIRECT_FIELD_APPLICABILITY_SCHEMA_ID: &str =
    "resource.stage1_direct.field_applicability.v1";
pub const RESOURCE_STAGE1_DIRECT_CUSTOM_FIELD_PREFIX: &str = "custom_fields.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stage1DirectFrozenPlanFieldSet {
    pub pipeline_id: String,
    pub pipeline_version: u16,
    pub plan_hash: String,
    pub classification_id: String,
    pub classification_display_name: String,
    pub classification_description: String,
    pub field_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stage1DirectLegacyUnscopedFieldSet {
    pub provenance: String,
    pub field_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stage1DirectFieldApplicabilitySnapshot {
    pub schema_id: String,
    pub root_plan: Stage1DirectFrozenPlanFieldSet,
    pub item_plans: Vec<Stage1DirectFrozenPlanFieldSet>,
    pub legacy_unscoped: Stage1DirectLegacyUnscopedFieldSet,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Stage1DirectFrozenSessionPolicy {
    pub schema_id: String,
    pub strategy: String,
    pub boundary_relative_path: String,
    pub field_applicability: Stage1DirectFieldApplicabilitySnapshot,
}

pub type Stage1WorkflowDefinition = Stage1WorkflowPresentation;

/// Returns the immutable V1 itemization policy. It is shared by session
/// creation and recovery admission so later code changes cannot reinterpret a
/// persisted direct session through a near-identical local copy.
#[must_use]
pub fn stage1_direct_itemization_policy() -> Value {
    json!({
        "schema_id": RESOURCE_STAGE1_DIRECT_ITEMIZATION_POLICY_SCHEMA_ID,
        "strategy": "boundary_agent_owned",
        "boundary_relative_path": ".",
    })
}

/// Freezes target applicability beside the immutable field contracts.  The
/// policy is persisted with the session, so recovery never consults a mutable
/// scheme or reconstructs classification membership from field-name prefixes.
#[must_use]
pub fn stage1_direct_frozen_session_policy(
    pipeline: &ResourceIndexPipelineBatchSnapshot,
    custom_fields: &[ResourceIndexPipelineFieldContract],
) -> Option<Value> {
    let (_, policy) = stage1_direct_frozen_field_state(pipeline, custom_fields)?;
    serde_json::to_value(policy).ok()
}

/// Collects the exact frozen field contract set consumed by direct Stage 1.
/// Duplicate IDs are tolerated only when their contracts are byte-for-byte
/// equivalent; divergent duplicates make the snapshot unsuitable for direct
/// execution.
#[must_use]
pub fn stage1_direct_pipeline_field_catalog(
    pipeline: &ResourceIndexPipelineBatchSnapshot,
    custom_fields: &[ResourceIndexPipelineFieldContract],
) -> Option<Vec<ResourceIndexPipelineFieldContract>> {
    stage1_direct_frozen_field_state(pipeline, custom_fields).map(|(fields, _)| fields)
}

/// Converts the editable scheme representation once at the Stage 1 boundary.
/// Every caller freezes the same namespaced contract; executor and storage must
/// not maintain separate interpretations of custom fields.
#[must_use]
pub fn stage1_direct_custom_field_contracts(
    custom_fields: &[ResourceIndexCustomFieldDefinition],
) -> Option<Vec<ResourceIndexPipelineFieldContract>> {
    let mut field_ids = BTreeSet::new();
    custom_fields
        .iter()
        .map(|definition| {
            definition.validate().ok()?;
            let field_id = format!(
                "{RESOURCE_STAGE1_DIRECT_CUSTOM_FIELD_PREFIX}{}",
                definition.field_id
            );
            if !field_ids.insert(field_id.clone()) {
                return None;
            }
            let (value_type, cardinality) = match definition.format {
                ResourceIndexCustomFieldFormat::Paragraph => (
                    ResourceIndexPipelineFieldValueType::LongText,
                    ResourceIndexPipelineFieldCardinality::Single,
                ),
                ResourceIndexCustomFieldFormat::SingleTerm
                | ResourceIndexCustomFieldFormat::SingleChoice => (
                    ResourceIndexPipelineFieldValueType::Text,
                    ResourceIndexPipelineFieldCardinality::Single,
                ),
                ResourceIndexCustomFieldFormat::TermList
                | ResourceIndexCustomFieldFormat::MultiChoice => (
                    ResourceIndexPipelineFieldValueType::Text,
                    ResourceIndexPipelineFieldCardinality::Multiple,
                ),
            };
            let field = ResourceIndexPipelineFieldContract {
                field_id,
                display_name: definition.display_name.clone(),
                explanation: definition.effective_explanation().to_owned(),
                filling_requirement: definition.instructions.clone(),
                value_type,
                cardinality,
                minimum_values: definition.min_values,
                maximum_values: definition.max_values,
                json_object_contract: None,
                // Legacy scheme fields predate target scoping. The frozen
                // policy, not this compatibility value, grants package+item.
                scope: ResourceIndexPipelineFieldScope::ResourcePackage,
                producer: ResourceIndexPipelineFieldProducer::Llm,
                unknown_policy: ResourceIndexPipelineUnknownPolicy::Forbidden,
                evidence_requirement: ResourceIndexPipelineEvidenceRequirement::None,
                index_projection: Default::default(),
                quality_rules: definition
                    .options
                    .chunks(8)
                    .enumerate()
                    .map(|(index, options)| {
                        Some(format!(
                            "Allowed options part {}: {}",
                            index.saturating_add(1),
                            serde_json::to_string(options).ok()?
                        ))
                    })
                    .collect::<Option<Vec<_>>>()?,
                activation_profiles: Vec::new(),
            };
            field.validate().ok()?;
            Some(field)
        })
        .collect()
}

/// Resolves the current Direct contract for one target without broadening it
/// to every field present in the pipeline snapshot. This is also used by the
/// published-index reader when it builds a current-projection manifest.
#[must_use]
pub fn stage1_direct_pipeline_target_field_catalog(
    pipeline: &ResourceIndexPipelineBatchSnapshot,
    custom_fields: &[ResourceIndexPipelineFieldContract],
    target_kind: ResourceStage1PendingResourceTargetKind,
    classification_id: &str,
) -> Option<Vec<ResourceIndexPipelineFieldContract>> {
    let (fields, policy) = stage1_direct_frozen_field_state(pipeline, custom_fields)?;
    let plan_field_ids = match target_kind {
        ResourceStage1PendingResourceTargetKind::Package => {
            if classification_id != policy.field_applicability.root_plan.classification_id {
                return None;
            }
            Some(&policy.field_applicability.root_plan.field_ids)
        }
        ResourceStage1PendingResourceTargetKind::Item => {
            if !pipeline
                .classification_definitions
                .iter()
                .any(|definition| definition.classification_id == classification_id)
            {
                return None;
            }
            policy
                .field_applicability
                .item_plans
                .iter()
                .find(|plan| plan.classification_id == classification_id)
                .map(|plan| &plan.field_ids)
        }
    };
    Some(
        fields
            .into_iter()
            .filter(|field| {
                plan_field_ids.is_some_and(|field_ids| field_ids.contains(&field.field_id))
                    || policy
                        .field_applicability
                        .legacy_unscoped
                        .field_ids
                        .contains(&field.field_id)
            })
            .collect(),
    )
}

fn stage1_direct_frozen_field_state(
    pipeline: &ResourceIndexPipelineBatchSnapshot,
    _custom_fields: &[ResourceIndexPipelineFieldContract],
) -> Option<(
    Vec<ResourceIndexPipelineFieldContract>,
    Stage1DirectFrozenSessionPolicy,
)> {
    pipeline.validate().ok()?;
    let mut fields = BTreeMap::new();
    let unified_fields = crate::pipeline::builtin_stage1_identity_field_definitions();
    let mut unified_ids = unified_fields
        .iter()
        .map(|field| field.field_id.clone())
        .collect::<Vec<_>>();
    unified_ids.sort();
    unified_ids.dedup();
    for field in &unified_fields {
        merge_field_contract(&mut fields, field)?;
    }
    let mut root_plan = frozen_plan_field_set(
        &pipeline.root_plan,
        ResourceIndexPipelineFieldScope::ResourcePackage,
        &mut BTreeMap::new(),
    )?;
    root_plan.field_ids.clear();
    let mut item_plans = pipeline
        .item_plans
        .iter()
        .map(|plan| {
            let mut frozen = frozen_plan_field_set(
                plan,
                ResourceIndexPipelineFieldScope::ResourceItem,
                &mut BTreeMap::new(),
            )?;
            frozen.field_ids.clone_from(&unified_ids);
            Some(frozen)
        })
        .collect::<Option<Vec<_>>>()?;
    item_plans.sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
    if item_plans
        .windows(2)
        .any(|pair| pair[0].classification_id == pair[1].classification_id)
    {
        return None;
    }

    if fields.is_empty() {
        return None;
    }
    let policy = Stage1DirectFrozenSessionPolicy {
        schema_id: RESOURCE_STAGE1_DIRECT_FROZEN_POLICY_SCHEMA_ID.to_owned(),
        strategy: "boundary_agent_owned".to_owned(),
        boundary_relative_path: ".".to_owned(),
        field_applicability: Stage1DirectFieldApplicabilitySnapshot {
            schema_id: RESOURCE_STAGE1_DIRECT_FIELD_APPLICABILITY_SCHEMA_ID.to_owned(),
            root_plan,
            item_plans,
            legacy_unscoped: Stage1DirectLegacyUnscopedFieldSet {
                provenance: "scheme.custom_fields".to_owned(),
                // Scheme fields remain readable as legacy formal data, but a
                // new Stage 1 run collects only the unified identity catalog.
                field_ids: Vec::new(),
            },
        },
    };
    Some((fields.into_values().collect(), policy))
}

fn frozen_plan_field_set(
    plan: &ResourceIndexPipelineCompiledPlan,
    expected_scope: ResourceIndexPipelineFieldScope,
    fields: &mut BTreeMap<String, ResourceIndexPipelineFieldContract>,
) -> Option<Stage1DirectFrozenPlanFieldSet> {
    let mut field_ids = BTreeMap::<String, ()>::new();
    for step in &plan.steps {
        for compiled in &step.fields {
            // A root orchestration plan also carries item-classification
            // intermediates. They are not package facts and must not poison or
            // broaden the package contract. The inverse rule applies to item
            // plans if a future compiler carries package-only intermediates.
            if compiled.field.scope != expected_scope
                && compiled.field.scope != ResourceIndexPipelineFieldScope::Relationship
            {
                continue;
            }
            merge_field_contract(fields, &compiled.field)?;
            field_ids.insert(compiled.field.field_id.clone(), ());
        }
    }
    Some(Stage1DirectFrozenPlanFieldSet {
        pipeline_id: plan.pipeline_id.clone(),
        pipeline_version: plan.pipeline_version,
        plan_hash: plan.plan_hash.clone(),
        classification_id: plan.classification_id.clone(),
        classification_display_name: if plan.display_name.trim().is_empty() {
            plan.classification_id.clone()
        } else {
            plan.display_name.clone()
        },
        classification_description: if plan.classification_description.trim().is_empty() {
            format!("Registered classification pipeline {}", plan.pipeline_id)
        } else {
            plan.classification_description.clone()
        },
        field_ids: field_ids.into_keys().collect(),
    })
}

fn merge_field_contract(
    fields: &mut BTreeMap<String, ResourceIndexPipelineFieldContract>,
    field: &ResourceIndexPipelineFieldContract,
) -> Option<()> {
    match fields.get(&field.field_id) {
        Some(existing) if existing == field => Some(()),
        Some(_) => None,
        None => {
            fields.insert(field.field_id.clone(), field.clone());
            Some(())
        }
    }
}

/// The canvas is built from the same engine constants used by state
/// transitions. The desktop only receives this immutable projection; it has no
/// endpoint for moving nodes, adding edges, or triggering execution.
#[must_use]
pub fn stage1_workflow_presentation() -> Stage1WorkflowPresentation {
    Stage1WorkflowPresentation::standard(
        RESOURCE_STAGE1_DIRECT_ENGINE_ID.to_owned(),
        RESOURCE_STAGE1_DIRECT_WORKFLOW_REVISION,
        workflow_digest(),
    )
}

fn workflow_digest() -> String {
    // Keep the digest coupled to the canonical contract graph without exposing
    // a mutable UI-owned source. Each value below is also a stable user-facing
    // workflow condition, not a prompt or execution parameter.
    const PARTS: &[&str] = &[
        RESOURCE_STAGE1_DIRECT_ENGINE_ID,
        "2",
        "freeze_inputs|读取正式资源结构|",
        "boundary|资源结构判断|",
        "build_research_targets|建立资源项事实任务|",
        "research|统一事实研究|",
        "dirty_followup|全部脏格一次合并补查|存在暂无或不确定字段；仅输入超限时分块",
        "consistency_review|统一事实一致性审查|",
        "classification|动态最终分类|",
        "technical_facts|按自身后缀采集属性|",
        "review|连续资源审查表|",
        "publish|批准并写入正式结构与索引|",
        "freeze_inputs>boundary|资源项数为 0",
        "freeze_inputs>build_research_targets|资源项数大于 0，跳过结构判断",
        "boundary>build_research_targets|结构已写入",
        "build_research_targets>research|",
        "research>dirty_followup|存在暂无或不确定字段",
        "research>consistency_review|没有待补查字段",
        "dirty_followup>consistency_review|",
        "consistency_review>classification|",
        "classification>technical_facts|全部资源项完成",
        "technical_facts>review|",
        "review>publish|红格数为 0 且人工批准",
    ];
    let mut hasher = Sha256::new();
    for part in PARTS {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use yichen_contracts::RESOURCE_INDEX_PIPELINE_PROFILE_QUICK;

    use super::*;

    #[test]
    fn workflow_is_valid_and_contains_the_skip_and_single_fact_sequence() {
        let presentation = stage1_workflow_presentation();
        presentation.validate().expect("workflow");
        assert_eq!(presentation.engine_id, RESOURCE_STAGE1_DIRECT_ENGINE_ID);
        assert_eq!(
            presentation.workflow_revision,
            RESOURCE_STAGE1_DIRECT_WORKFLOW_REVISION
        );
        assert_eq!(presentation.digest.len(), 64);
        assert!(presentation.edges.iter().any(|edge| {
            edge.from_node == "freeze_inputs"
                && edge.to_node == "build_research_targets"
                && edge.condition.as_deref() == Some("资源项数大于 0，跳过结构判断")
        }));
        let ordered = [
            "research",
            "dirty_followup",
            "consistency_review",
            "classification",
            "technical_facts",
            "review",
            "publish",
        ];
        assert!(ordered.iter().all(|node_id| {
            presentation
                .nodes
                .iter()
                .any(|node| node.node_id == *node_id)
        }));
        assert!(
            presentation
                .nodes
                .iter()
                .all(|node| node.node_id != "verification")
        );
    }

    #[test]
    fn frozen_policy_preserves_plan_membership_and_ignores_scheme_fields() {
        let pipeline = crate::pipeline::resource_index_pipeline_batch_snapshot(
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("built-in snapshot");
        let fields =
            stage1_direct_pipeline_field_catalog(&pipeline, &[]).expect("direct field catalog");
        let policy: Stage1DirectFrozenSessionPolicy = serde_json::from_value(
            stage1_direct_frozen_session_policy(&pipeline, &[]).expect("direct policy"),
        )
        .expect("typed policy");

        let unified_ids = crate::pipeline::builtin_stage1_identity_field_definitions()
            .into_iter()
            .map(|field| field.field_id)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            policy
                .field_applicability
                .root_plan
                .field_ids
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            BTreeSet::new()
        );
        for plan in &pipeline.item_plans {
            let frozen = policy
                .field_applicability
                .item_plans
                .iter()
                .find(|frozen| frozen.classification_id == plan.classification_id)
                .expect("every item plan is mapped");
            assert_eq!(
                frozen.field_ids.iter().cloned().collect::<BTreeSet<_>>(),
                unified_ids
            );
            assert!(
                frozen.field_ids.windows(2).all(|pair| pair[0] < pair[1]),
                "unified Stage1 field IDs must be sorted and unique"
            );
        }
        let package_ids = stage1_direct_pipeline_target_field_catalog(
            &pipeline,
            &[],
            ResourceStage1PendingResourceTargetKind::Package,
            &pipeline.root_plan.classification_id,
        )
        .expect("package contract")
        .into_iter()
        .map(|field| field.field_id)
        .collect::<BTreeSet<_>>();
        assert_eq!(package_ids, BTreeSet::new());
        for plan in pipeline.item_plans.iter().take(2) {
            let selected = stage1_direct_pipeline_target_field_catalog(
                &pipeline,
                &[],
                ResourceStage1PendingResourceTargetKind::Item,
                &plan.classification_id,
            )
            .expect("item contract")
            .into_iter()
            .map(|field| field.field_id)
            .collect::<BTreeSet<_>>();
            assert_eq!(selected, unified_ids);
            assert_ne!(selected, package_ids);
        }
        assert_eq!(
            fields
                .iter()
                .map(|field| field.field_id.clone())
                .collect::<BTreeSet<_>>()
                .len(),
            fields.len()
        );

        let collision = crate::pipeline::builtin_stage1_identity_field_definitions()
            .into_iter()
            .next()
            .expect("unified identity field");
        assert_eq!(
            stage1_direct_pipeline_field_catalog(&pipeline, &[collision])
                .expect("scheme fields cannot alter the active Stage 1 catalog"),
            fields
        );
    }

    #[test]
    fn scheme_custom_fields_do_not_expand_new_stage1_fact_targets() {
        let definitions = vec![ResourceIndexCustomFieldDefinition {
            field_id: "audience".to_owned(),
            display_name: "Audience".to_owned(),
            explanation: "Intended audience".to_owned(),
            instructions: "Choose one audience.".to_owned(),
            format: ResourceIndexCustomFieldFormat::SingleChoice,
            min_values: 1,
            max_values: 1,
            options: vec!["general".to_owned(), "specialist".to_owned()],
        }];
        let contracts =
            stage1_direct_custom_field_contracts(&definitions).expect("custom contracts");
        assert_eq!(contracts.len(), 1);
        assert_eq!(contracts[0].field_id, "custom_fields.audience");
        assert_eq!(
            contracts[0].cardinality,
            ResourceIndexPipelineFieldCardinality::Single
        );

        let pipeline = crate::pipeline::resource_index_pipeline_batch_snapshot(
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("pipeline");
        let mut expected = crate::pipeline::builtin_stage1_identity_field_definitions();
        expected.sort_by(|left, right| left.field_id.cmp(&right.field_id));
        let package = stage1_direct_pipeline_target_field_catalog(
            &pipeline,
            &contracts,
            ResourceStage1PendingResourceTargetKind::Package,
            &pipeline.root_plan.classification_id,
        )
        .expect("package fields");
        let item = stage1_direct_pipeline_target_field_catalog(
            &pipeline,
            &contracts,
            ResourceStage1PendingResourceTargetKind::Item,
            &pipeline.item_plans[0].classification_id,
        )
        .expect("item fields");
        assert!(package.is_empty(), "package is a zero-field host container");
        assert_eq!(item, expected);
        let policy: Stage1DirectFrozenSessionPolicy = serde_json::from_value(
            stage1_direct_frozen_session_policy(&pipeline, &contracts).expect("direct policy"),
        )
        .expect("typed policy");
        assert!(
            policy
                .field_applicability
                .legacy_unscoped
                .field_ids
                .is_empty()
        );
    }
}
