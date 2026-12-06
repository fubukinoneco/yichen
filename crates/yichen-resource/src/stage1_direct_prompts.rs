//! Prompt rendering for the direct-write Stage 1 engine.
//!
//! This module deliberately does not reuse the legacy response-schema protocol.
//! The Workbench owns its task planning and tool use; the resource host only
//! renders the frozen business contract that a Stage 1 task needs to see.

use std::collections::BTreeSet;
use std::fmt;

use yichen_contracts::{
    RESOURCE_STAGE1_DIRECT_CLASSIFICATION_PROMPT_ID, RESOURCE_STAGE1_DIRECT_CONSISTENCY_PROMPT_ID,
    RESOURCE_STAGE1_DIRECT_DIRTY_FOLLOWUP_PROMPT_ID, ResourceIndexClassificationDefinition,
    ResourceIndexPipelineFieldContract, ResourceStage1DirectPromptCatalog,
    default_resource_stage1_direct_prompt_catalog,
};

pub use yichen_contracts::ResourceStage1DirectPromptKind;

const MAX_PROMPT_DYNAMIC_TEXT_BYTES: usize = 256 * 1024;
const FACT_WRITE_WIRE_CONSTRAINTS: &str = r#"【事实提交编码】
每个 cells 元素只含 field_id、value、dirty、source；dirty 固定为 0=确定、2=暂无、3=不确定。
暂无固定写：dirty=2，value="暂无"；没有合法来源时 source="暂无"。
合法示例（... 仅为占位，实际使用当前 field_id）：{"field_id":"...","value":"暂无","dirty":2,"source":"暂无"}
dirty=2 有直接证据时，source 改写为 URL 或非空 URL 数组。
dirty=0 时 value 写实际业务值，source 写直接支持该值的 URL 或非空 URL 数组，不能写 LLM。
dirty=3 时有候选就写候选值，没有候选就写 "暂无"；source 写 URL、非空 URL 数组或 LLM。
不要写 JSON null、字符串 "null"、空字符串或空数组 []。
classification 的 dirty 只能为 0 或 3；dirty=0 时 source 只能是 URL 或 URL 数组，dirty=3 时 source 也可写 LLM。
schema 拒绝表示整次提交没有执行；重试仍提交完整 cells 与 classification，只修正工具指出的错误格，不省略其余合法格。"#;
const FACT_WRITE_SEQUENCE_CONSTRAINTS: &str = "【提交顺序】先研究并填写全部统一事实字段，再从当前动态分类列表中选择分类，最后一次调用事实提交工具写入整行。工具由宿主代管内部版本与完成状态；不要输出完成口令。";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceStage1DirectPromptError {
    InvalidDynamicInput,
    DynamicInputTooLarge,
}

impl fmt::Display for ResourceStage1DirectPromptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidDynamicInput => "stage1 direct prompt dynamic input is invalid",
            Self::DynamicInputTooLarge => "stage1 direct prompt dynamic input is too large",
        })
    }
}

impl std::error::Error for ResourceStage1DirectPromptError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceStage1DirectPromptInput<'a> {
    pub target_summary: &'a str,
    /// The exact field contracts frozen with the direct session.  The direct
    /// engine must not reconstruct this from mutable legacy prompt settings.
    pub fields: &'a [ResourceIndexPipelineFieldContract],
    pub classifications: &'a [ResourceIndexClassificationDefinition],
}

impl<'a> ResourceStage1DirectPromptInput<'a> {
    pub fn validate(&self) -> Result<(), ResourceStage1DirectPromptError> {
        if self.target_summary.trim().is_empty()
            || self.target_summary.len() > MAX_PROMPT_DYNAMIC_TEXT_BYTES
            || self.classifications.is_empty()
        {
            return Err(ResourceStage1DirectPromptError::InvalidDynamicInput);
        }
        let dynamic_size = self.target_summary.len()
            + self
                .fields
                .iter()
                .map(|field| {
                    field.field_id.len()
                        + field.display_name.len()
                        + field.explanation.len()
                        + field.filling_requirement.len()
                })
                .sum::<usize>()
            + self
                .classifications
                .iter()
                .map(|classification| {
                    classification.classification_id.len()
                        + classification.display_name.len()
                        + classification.explanation.len()
                })
                .sum::<usize>();
        if dynamic_size > MAX_PROMPT_DYNAMIC_TEXT_BYTES {
            return Err(ResourceStage1DirectPromptError::DynamicInputTooLarge);
        }
        let field_ids = self
            .fields
            .iter()
            .map(|field| field.field_id.as_str())
            .collect::<BTreeSet<_>>();
        let classification_ids = self
            .classifications
            .iter()
            .map(|classification| classification.classification_id.as_str())
            .collect::<BTreeSet<_>>();
        if field_ids.len() != self.fields.len()
            || classification_ids.len() != self.classifications.len()
        {
            return Err(ResourceStage1DirectPromptError::InvalidDynamicInput);
        }
        if self.fields.iter().any(|field| field.validate().is_err())
            || self
                .classifications
                .iter()
                .any(|classification| classification.validate().is_err())
        {
            return Err(ResourceStage1DirectPromptError::InvalidDynamicInput);
        }
        Ok(())
    }
}

#[must_use]
pub fn render_stage1_direct_field_contract_lines(
    fields: &[ResourceIndexPipelineFieldContract],
) -> String {
    fields
        .iter()
        .map(|field| {
            format!(
                "{} | {}：{}；值结构：{}；数量：{}；{}；填写要求：{}",
                field.field_id,
                field.display_name,
                field.explanation,
                render_value_shape(field),
                render_cardinality(field),
                if field.minimum_values == 0 {
                    "选填"
                } else {
                    "必填"
                },
                field.filling_requirement,
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn render_stage1_direct_classification_lines(
    classifications: &[ResourceIndexClassificationDefinition],
) -> String {
    classifications
        .iter()
        .map(|classification| {
            format!(
                "{} | {}：{}",
                classification.classification_id,
                classification.display_name,
                classification.explanation
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn render_stage1_direct_prompt(
    kind: ResourceStage1DirectPromptKind,
    input: Option<&ResourceStage1DirectPromptInput<'_>>,
) -> Result<String, ResourceStage1DirectPromptError> {
    render_stage1_direct_prompt_from_catalog(
        &default_resource_stage1_direct_prompt_catalog(),
        kind,
        input,
    )
}

/// Renders the exact catalog frozen in a direct Stage 1 session.  The
/// editable business template is intentionally the only setting-supplied
/// portion; source fences, tool grants and table contracts stay host-owned.
pub fn render_stage1_direct_prompt_from_catalog(
    catalog: &ResourceStage1DirectPromptCatalog,
    kind: ResourceStage1DirectPromptKind,
    input: Option<&ResourceStage1DirectPromptInput<'_>>,
) -> Result<String, ResourceStage1DirectPromptError> {
    catalog
        .validate()
        .map_err(|_| ResourceStage1DirectPromptError::InvalidDynamicInput)?;
    let task_template = catalog
        .template(kind)
        .ok_or(ResourceStage1DirectPromptError::InvalidDynamicInput)?
        .task_template
        .as_str();
    match kind {
        ResourceStage1DirectPromptKind::Boundary => Ok(format!(
            "{}\n\n{}",
            catalog.common_constraints, task_template
        )),
        ResourceStage1DirectPromptKind::Fact => {
            let input = input.ok_or(ResourceStage1DirectPromptError::InvalidDynamicInput)?;
            input.validate()?;
            let field_lines = if input.fields.is_empty() {
                "当前资源没有需要模型填写的事实字段。".to_owned()
            } else {
                render_stage1_direct_field_contract_lines(input.fields)
            };
            let dirty_followup = catalog.templates.iter().find(|template| {
                template.prompt_id == RESOURCE_STAGE1_DIRECT_DIRTY_FOLLOWUP_PROMPT_ID
            });
            let consistency = catalog.templates.iter().find(|template| {
                template.prompt_id == RESOURCE_STAGE1_DIRECT_CONSISTENCY_PROMPT_ID
            });
            let classification = catalog.templates.iter().find(|template| {
                template.prompt_id == RESOURCE_STAGE1_DIRECT_CLASSIFICATION_PROMPT_ID
            });
            let (Some(dirty_followup), Some(consistency), Some(classification)) =
                (dirty_followup, consistency, classification)
            else {
                return Ok(format!(
                    "{}\n\n【当前资源】\n{}\n\n【要求填写的字段】\n{}\n\n【可选分类】\n{}\n\n{}",
                    catalog.common_constraints,
                    input.target_summary,
                    field_lines,
                    render_stage1_direct_classification_lines(input.classifications),
                    task_template,
                ));
            };
            Ok(format!(
                "{}\n\n【当前资源】\n{}\n\n【统一事实字段】\n{}\n\n【统一事实研究】\n{}\n\n【脏格定向补查】\n{}\n\n【一致性审查】\n{}\n\n【当前可选分类】\n{}\n\n【最终分类】\n{}\n\n{}\n\n{}",
                catalog.common_constraints,
                input.target_summary,
                field_lines,
                task_template,
                dirty_followup.task_template,
                consistency.task_template,
                render_stage1_direct_classification_lines(input.classifications),
                classification.task_template,
                FACT_WRITE_WIRE_CONSTRAINTS,
                FACT_WRITE_SEQUENCE_CONSTRAINTS,
            ))
        }
        ResourceStage1DirectPromptKind::Verification => {
            let input = input.ok_or(ResourceStage1DirectPromptError::InvalidDynamicInput)?;
            input.validate()?;
            let field_lines = if input.fields.is_empty() {
                "当前资源没有需要模型填写的事实字段。".to_owned()
            } else {
                render_stage1_direct_field_contract_lines(input.fields)
            };
            Ok(format!(
                "{}\n\n【当前资源】\n{}\n\n【要求填写的字段】\n{}\n\n【可选分类】\n{}\n\n{}",
                catalog.common_constraints,
                input.target_summary,
                field_lines,
                render_stage1_direct_classification_lines(input.classifications),
                task_template,
            ))
        }
    }
}

fn render_value_shape(field: &ResourceIndexPipelineFieldContract) -> &'static str {
    match field.value_type {
        yichen_contracts::ResourceIndexPipelineFieldValueType::Text => "文本",
        yichen_contracts::ResourceIndexPipelineFieldValueType::LongText => "长文本",
        yichen_contracts::ResourceIndexPipelineFieldValueType::Integer => "整数",
        yichen_contracts::ResourceIndexPipelineFieldValueType::Decimal => "小数",
        yichen_contracts::ResourceIndexPipelineFieldValueType::Boolean => "布尔值",
        yichen_contracts::ResourceIndexPipelineFieldValueType::Url => "网址",
        yichen_contracts::ResourceIndexPipelineFieldValueType::Date => "日期",
        yichen_contracts::ResourceIndexPipelineFieldValueType::JsonObject => "结构化对象",
    }
}

fn render_cardinality(field: &ResourceIndexPipelineFieldContract) -> String {
    let count = match field.cardinality {
        yichen_contracts::ResourceIndexPipelineFieldCardinality::Single => "单值",
        yichen_contracts::ResourceIndexPipelineFieldCardinality::Multiple => "多值",
    };
    format!(
        "{}（{} 至 {} 项）",
        count, field.minimum_values, field.maximum_values
    )
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceIndexPipelineEvidenceRequirement, ResourceIndexPipelineFieldCardinality,
        ResourceIndexPipelineFieldProducer, ResourceIndexPipelineFieldScope,
        ResourceIndexPipelineFieldValueType, ResourceIndexPipelineUnknownPolicy,
    };

    use super::*;

    fn field() -> ResourceIndexPipelineFieldContract {
        ResourceIndexPipelineFieldContract {
            field_id: "fact.original_name".to_owned(),
            display_name: "标准原名".to_owned(),
            explanation: "以权威来源确认资源的标准原名。".to_owned(),
            filling_requirement: "每个确定值附直接支持它的来源。".to_owned(),
            value_type: ResourceIndexPipelineFieldValueType::Text,
            cardinality: ResourceIndexPipelineFieldCardinality::Multiple,
            minimum_values: 1,
            maximum_values: 8,
            json_object_contract: None,
            scope: ResourceIndexPipelineFieldScope::ResourceItem,
            producer: ResourceIndexPipelineFieldProducer::Llm,
            unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
            evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Required,
            index_projection: Default::default(),
            quality_rules: vec!["保留来源中的文字形式。".to_owned()],
            activation_profiles: Vec::new(),
        }
    }

    fn classifications() -> Vec<ResourceIndexClassificationDefinition> {
        vec![ResourceIndexClassificationDefinition {
            classification_id: "resource.game".to_owned(),
            display_name: "电子游戏".to_owned(),
            explanation: "以电子游戏程序及其内容为主体的资源".to_owned(),
        }]
    }

    #[test]
    fn fact_prompt_uses_frozen_chinese_contract_lines() {
        let fields = vec![field()];
        let prompt = render_stage1_direct_prompt(
            ResourceStage1DirectPromptKind::Fact,
            Some(&ResourceStage1DirectPromptInput {
                target_summary: "艾尔登法环 OST 中的 01_Elden Ring.mp3",
                fields: &fields,
                classifications: &classifications(),
            }),
        )
        .expect("prompt");
        assert!(prompt.contains("resource.game | 电子游戏：以电子游戏程序及其内容为主体的资源"));
        assert!(prompt.contains("标准原名：以权威来源确认资源的标准原名。"));
        assert!(prompt.contains("填写全部统一事实字段"));
        assert!(prompt.contains("选择分类"));
        assert!(prompt.contains("【当前可选分类】"));
        assert!(!prompt.contains("【当前分类管道】"));
        assert!(prompt.contains("宿主代管内部版本"));
        assert!(prompt.contains(r#"{"field_id":"...","value":"暂无","dirty":2,"source":"暂无"}"#));
        assert!(prompt.contains("不要写 JSON null、字符串 \"null\"、空字符串或空数组 []"));
        assert!(prompt.contains("暂无固定写：dirty=2，value=\"暂无\""));
        assert!(prompt.contains("没有合法来源时 source=\"暂无\""));
        assert!(!prompt.contains(r#""value":null"#));
        assert!(!prompt.contains("最多三次聚焦检索"));
    }

    #[test]
    fn default_fact_prompt_states_the_absolute_game_software_split() {
        let classifications = yichen_contracts::default_resource_index_classification_definitions();
        let prompt = render_stage1_direct_classification_lines(&classifications);

        assert!(prompt.contains(
            "resource.game | Game：Video games and other interactive digital games. Choose resource.game for a game; never route a game through resource.software."
        ));
        assert!(prompt.contains(
            "resource.software | Software：Non-game applications, utilities, developer tools, and other software packages. Choose resource.software only when the primary resource is not a game."
        ));
    }

    #[test]
    fn direct_prompts_do_not_require_a_legacy_json_reply() {
        let prompt = render_stage1_direct_prompt(ResourceStage1DirectPromptKind::Boundary, None)
            .expect("boundary prompt");
        assert!(prompt.contains("最小资源项"));
        assert!(prompt.contains("父目录和它的后代不能同时成为资源项"));
        assert!(prompt.contains("工具返回成功，本任务即完成"));
        assert!(!prompt.contains("response_schema"));
        assert!(!prompt.contains("current-target evidence"));
        assert!(!prompt.contains("WORKBENCH_TASK_COMPLETE"));
    }
}
