use serde_json::Value;
use yichen_contracts::{
    ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineFieldValueType,
    ResourceIndexPipelineUnknownPolicy, ResourceStage2PipelineNodeConfig,
    ResourceStage2PipelineVersion, ResourceStage2Stage1FactContext,
};

use super::{Stage2DomainError, validate_stage2_pipeline};

const ORIGINAL_TITLE_FIELD_ID: &str = "identity.original_title";
const RESPONSIBLE_ENTITIES_FIELD_ID: &str = "identity.responsible_entities";
const EDITION_OR_VERSION_FIELD_ID: &str = "identity.edition_or_version";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2PromptSection {
    pub title: String,
    pub body: String,
}

pub struct Stage2PromptCompileInput<'a> {
    pub pipeline: &'a ResourceStage2PipelineVersion,
    pub node_id: &'a str,
    pub stage1_fact_context: &'a ResourceStage2Stage1FactContext,
    pub additional_prompt: &'a str,
}

/// Builds one complete, self-contained prompt for one Stage 2 node. The model
/// receives only the three Stage 1 identity facts needed to find the resource
/// and the current node's task. It never receives previous node output.
pub fn compile_stage2_prompt(
    input: Stage2PromptCompileInput<'_>,
) -> Result<Vec<Stage2PromptSection>, Stage2DomainError> {
    validate_stage2_pipeline(input.pipeline)?;
    input
        .stage1_fact_context
        .validate()
        .map_err(|_| Stage2DomainError::validation("frozen Stage 1 fact context is invalid"))?;
    if !input
        .pipeline
        .output_manifest
        .classification_definitions
        .iter()
        .any(|definition| {
            definition.classification_id
                == input
                    .stage1_fact_context
                    .resolved_classification
                    .classification_id
        })
    {
        return Err(Stage2DomainError::validation(
            "frozen Stage 1 classification does not match the Stage 2 pipeline",
        ));
    }

    let node = input
        .pipeline
        .nodes
        .iter()
        .find(|node| node.node_id == input.node_id)
        .ok_or_else(|| Stage2DomainError::not_found("prompt node is missing"))?;
    let ResourceStage2PipelineNodeConfig::PromptStep { prompt_entry_id } = &node.config else {
        return Err(Stage2DomainError::invalid_state(
            "only a Stage 2 task node can compile a model prompt",
        ));
    };
    let prompt = input
        .pipeline
        .prompts
        .iter()
        .find(|prompt| prompt.prompt_entry_id == *prompt_entry_id)
        .ok_or_else(|| Stage2DomainError::not_found("prompt entry is missing"))?;
    let task = prompt.goal.trim();
    if task.is_empty() {
        return Err(Stage2DomainError::validation(
            "Stage 2 task template must not be empty",
        ));
    }

    let contracts = node
        .output_field_ids
        .iter()
        .map(|field_id| {
            input
                .pipeline
                .output_manifest
                .field_definitions
                .iter()
                .find(|contract| contract.field_id == *field_id)
                .ok_or_else(|| Stage2DomainError::invalid_state("prompt field contract is missing"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut sections = vec![
        section("本节点任务", task),
        section(
            "资源身份",
            &format!(
                "原名：{}\n作者或责任主体：{}\n版本：{}",
                render_fact(input.stage1_fact_context, ORIGINAL_TITLE_FIELD_ID)
                    .or_else(|| render_identity_fallback(&input.stage1_fact_context.identity))
                    .unwrap_or_else(|| "暂无".to_owned()),
                render_fact(input.stage1_fact_context, RESPONSIBLE_ENTITIES_FIELD_ID)
                    .unwrap_or_else(|| "暂无".to_owned()),
                render_fact(input.stage1_fact_context, EDITION_OR_VERSION_FIELD_ID)
                    .unwrap_or_else(|| "暂无".to_owned()),
            ),
        ),
        section("字段合同", &render_field_contracts(&contracts)),
    ];
    if !prompt.method_guidance.trim().is_empty() {
        sections.push(section("方法", prompt.method_guidance.trim()));
    }
    if !prompt.extra_requirements.trim().is_empty() {
        sections.push(section("补充约束", prompt.extra_requirements.trim()));
    }
    let additional_prompt = input.additional_prompt.trim();
    if !additional_prompt.is_empty() {
        sections.push(section("追加要求", additional_prompt));
    }
    sections.push(section("提交格式", &render_submit_contract(&contracts)));
    Ok(sections)
}

fn render_field_contracts(contracts: &[&ResourceIndexPipelineFieldContract]) -> String {
    contracts
        .iter()
        .map(|contract| {
            let missing = if contract.unknown_policy
                == ResourceIndexPipelineUnknownPolicy::Forbidden
                && contract.minimum_values > 0
            {
                "禁止"
            } else {
                "允许"
            };
            let mut line = format!(
                "- {}：{}；含义={}；类型={} {}，数量={}..{}；缺失={}；来源={}",
                contract.field_id,
                contract.display_name,
                contract.explanation,
                value_type_name(contract.value_type),
                cardinality_name(contract.cardinality),
                contract.minimum_values,
                contract.maximum_values,
                missing,
                evidence_name(contract.evidence_requirement),
            );
            if let Some(object) = &contract.json_object_contract {
                let properties = object
                    .properties
                    .iter()
                    .map(|property| {
                        format!(
                            "{}:{} {} {}..{}",
                            property.property_id,
                            value_type_name(property.value_type),
                            cardinality_name(property.cardinality),
                            property.minimum_values,
                            property.maximum_values,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("，");
                line.push_str(&format!("；对象字段=[{properties}]"));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_submit_contract(contracts: &[&ResourceIndexPipelineFieldContract]) -> String {
    let optional = contracts.iter().find(|contract| {
        contract.unknown_policy != ResourceIndexPipelineUnknownPolicy::Forbidden
            || contract.minimum_values == 0
    });
    let required = contracts.iter().find(|contract| {
        contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden
            && contract.minimum_values > 0
    });
    let mut lines = vec![
        "一次调用 submit_stage2_node_result，且只提交字段合同中列出的全部 field_id。".to_owned(),
        "有结果时 values 严格遵守字段类型和数量；来源为必需时必须提交 sources，其他字段没有来源就省略 sources。".to_owned(),
    ];
    if let Some(contract) = optional {
        lines.push(format!(
            "可缺失字段无可靠结果时唯一写法是 values=[\"暂无\"]；完整示例：{{\"fields\":[{{\"field_id\":\"{}\",\"values\":[\"暂无\"]}}]}}。",
            contract.field_id
        ));
    }
    if let Some(contract) = required {
        lines.push(format!(
            "必填字段 {} 不得使用“暂无”，必须提交 {}..{} 个合格值；若工具拒绝，按 issues 的原因修正后重提。",
            contract.field_id, contract.minimum_values, contract.maximum_values
        ));
    }
    lines.push(
        "典型反例：values=null、values=[]、values=[null]、values=[\"null\"]、values=[\"\"]，以及把“暂无”与其他值混合。"
            .to_owned(),
    );
    lines.join("\n")
}

const fn value_type_name(value_type: ResourceIndexPipelineFieldValueType) -> &'static str {
    match value_type {
        ResourceIndexPipelineFieldValueType::Text => "text",
        ResourceIndexPipelineFieldValueType::LongText => "long_text",
        ResourceIndexPipelineFieldValueType::Integer => "integer",
        ResourceIndexPipelineFieldValueType::Decimal => "decimal",
        ResourceIndexPipelineFieldValueType::Boolean => "boolean",
        ResourceIndexPipelineFieldValueType::Url => "url",
        ResourceIndexPipelineFieldValueType::Date => "date",
        ResourceIndexPipelineFieldValueType::JsonObject => "json_object",
    }
}

const fn cardinality_name(cardinality: ResourceIndexPipelineFieldCardinality) -> &'static str {
    match cardinality {
        ResourceIndexPipelineFieldCardinality::Single => "single",
        ResourceIndexPipelineFieldCardinality::Multiple => "multiple",
    }
}

const fn evidence_name(requirement: ResourceIndexPipelineEvidenceRequirement) -> &'static str {
    match requirement {
        ResourceIndexPipelineEvidenceRequirement::None => "不需要",
        ResourceIndexPipelineEvidenceRequirement::Optional => "可选",
        ResourceIndexPipelineEvidenceRequirement::Required => "必需",
    }
}

impl Stage2PromptSection {
    #[must_use]
    pub fn render_all(sections: &[Self]) -> String {
        sections
            .iter()
            .map(|section| format!("## {}\n{}", section.title, section.body))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

fn section(title: &str, body: &str) -> Stage2PromptSection {
    Stage2PromptSection {
        title: title.to_owned(),
        body: body.to_owned(),
    }
}

fn render_fact(context: &ResourceStage2Stage1FactContext, field_id: &str) -> Option<String> {
    let values = &context
        .facts
        .iter()
        .find(|fact| fact.field_id == field_id)?
        .values;
    let rendered = values
        .iter()
        .filter_map(render_identity_value)
        .collect::<Vec<_>>();
    (!rendered.is_empty()).then(|| rendered.join("；"))
}

fn render_identity_fallback(identity: &Value) -> Option<String> {
    ["original_title", "title", "canonical_name", "name"]
        .iter()
        .find_map(|key| identity.get(*key).and_then(render_identity_value))
}

fn render_identity_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(value) => {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        }
        Value::Object(value) => {
            let name = value.get("name").and_then(Value::as_str).map(str::trim);
            let role = value.get("role").and_then(Value::as_str).map(str::trim);
            match (
                name.filter(|value| !value.is_empty()),
                role.filter(|value| !value.is_empty()),
            ) {
                (Some(name), Some(role)) => Some(format!("{name}（{role}）")),
                (Some(name), None) => Some(name.to_owned()),
                _ => serde_json::to_string(value).ok(),
            }
        }
        Value::Array(values) => {
            let values = values
                .iter()
                .filter_map(render_identity_value)
                .collect::<Vec<_>>();
            (!values.is_empty()).then(|| values.join("；"))
        }
        Value::Bool(_) | Value::Number(_) => serde_json::to_string(value).ok(),
    }
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceStage2Stage1BoundaryFact, ResourceStage2Stage1ClassificationFact,
        ResourceStage2Stage1Fact,
    };

    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID, resolve_stage2_pipeline,
        seed_stage2_catalogs,
    };

    fn fact_context(pipeline: &ResourceStage2PipelineVersion) -> ResourceStage2Stage1FactContext {
        let classification = pipeline.output_manifest.classification_definitions[0].clone();
        let classification = ResourceStage2Stage1ClassificationFact {
            classification_id: classification.classification_id,
            display_name: classification.display_name,
            explanation: classification.explanation,
        };
        let mut facts = vec![
            ResourceStage2Stage1Fact {
                field_id: ORIGINAL_TITLE_FIELD_ID.to_owned(),
                display_name: "原名".to_owned(),
                values: vec![serde_json::json!("Example Work")],
            },
            ResourceStage2Stage1Fact {
                field_id: RESPONSIBLE_ENTITIES_FIELD_ID.to_owned(),
                display_name: "创作者、责任主体及角色".to_owned(),
                values: vec![serde_json::json!({"name": "Example Studio", "role": "作者"})],
            },
            ResourceStage2Stage1Fact {
                field_id: EDITION_OR_VERSION_FIELD_ID.to_owned(),
                display_name: "版本、版次或发行版本".to_owned(),
                values: vec![serde_json::json!("First edition")],
            },
            ResourceStage2Stage1Fact {
                field_id: "identity.release_time".to_owned(),
                display_name: "发行时间".to_owned(),
                values: vec![serde_json::json!("2025")],
            },
        ];
        facts.sort_by(|left, right| left.field_id.cmp(&right.field_id));
        ResourceStage2Stage1FactContext::new(
            serde_json::json!({"original_title": "Fallback title"}),
            classification.clone(),
            classification,
            ResourceStage2Stage1BoundaryFact {
                target_kind: yichen_contracts::ResourceStage1PendingResourceTargetKind::Item,
                mechanical_label: "must-not-enter-prompt.txt".to_owned(),
                relation: yichen_contracts::ResourceStage1PendingResourceRelation::Standalone,
                containing_group: None,
            },
            facts,
        )
        .expect("fact context")
    }

    #[test]
    fn prompt_contains_only_three_identity_facts_and_the_current_task() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("pipeline");
        let context = fact_context(&resolved.pipeline);
        let rendered = Stage2PromptSection::render_all(
            &compile_stage2_prompt(Stage2PromptCompileInput {
                pipeline: &resolved.pipeline,
                node_id: "encyclopedia",
                stage1_fact_context: &context,
                additional_prompt: "",
            })
            .expect("prompt"),
        );

        assert!(rendered.contains("Example Work"));
        assert!(rendered.contains("Example Studio（作者）"));
        assert!(rendered.contains("First edition"));
        assert!(rendered.contains("百度百科"));
        assert!(rendered.contains("维基百科"));
        assert!(rendered.contains("submit_stage2_node_result"));
        assert!(rendered.contains("复查"));
        assert!(!rendered.contains("must-not-enter-prompt.txt"));
        assert!(!rendered.contains("2025"));
        assert!(rendered.contains("## 字段合同"));
        assert!(rendered.contains("encyclopedia：百科说明"));
        assert!(rendered.contains("类型=json_object single，数量=0..1"));
        assert!(rendered.contains("values=[\"暂无\"]"));
        assert!(rendered.contains("values=[]"));
        assert!(!rendered.contains("上游"));
        assert!(!rendered.contains("current_revision"));
        assert!(!rendered.contains("finalize_step"));
    }

    #[test]
    fn prompt_uses_only_the_selected_pipeline_node_template() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID,
        )
        .expect("music pipeline");
        let context = fact_context(&resolved.pipeline);
        let rendered = Stage2PromptSection::render_all(
            &compile_stage2_prompt(Stage2PromptCompileInput {
                pipeline: &resolved.pipeline,
                node_id: "field-music_style_tags",
                stage1_fact_context: &context,
                additional_prompt: "",
            })
            .expect("prompt"),
        );

        assert!(rendered.contains("music_style_tags"));
        assert!(!rendered.contains("text_academic_assessment"));
        assert!(!rendered.contains("game_category_tags"));
    }

    #[test]
    fn prompt_rejects_a_fact_context_for_another_classification() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed");
        let text = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("text pipeline");
        let music = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_MUSIC_CLASSIFICATION_ID,
        )
        .expect("music pipeline");

        assert!(
            compile_stage2_prompt(Stage2PromptCompileInput {
                pipeline: &text.pipeline,
                node_id: "tags",
                stage1_fact_context: &fact_context(&music.pipeline),
                additional_prompt: "",
            })
            .is_err()
        );
    }
}
