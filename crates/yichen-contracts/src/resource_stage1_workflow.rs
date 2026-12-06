use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::resource_stage1_pending::{invalid, validate_sha256};
use crate::validation::validate_identifier;
use crate::{ContractValidationError, ResourceStage1SessionStage};

pub const RESOURCE_STAGE1_WORKFLOW_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE1_WORKFLOW_MAX_NODES: usize = 16;
pub const RESOURCE_STAGE1_WORKFLOW_MAX_EDGES: usize = 32;

/// Backend-authored, read-only presentation of the real Stage 1 workflow.
/// The desktop may pan and zoom this graph but must not edit or execute nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct Stage1WorkflowPresentation {
    pub schema_version: u16,
    pub engine_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub workflow_revision: u64,
    pub digest: String,
    pub nodes: Vec<Stage1WorkflowNode>,
    pub edges: Vec<Stage1WorkflowEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Stage1WorkflowNodeKind {
    FreezeInputs,
    Boundary,
    BuildResearchTargets,
    Research,
    DirtyFollowup,
    ConsistencyReview,
    Classification,
    TechnicalFacts,
    // Retained only so historical serialized presentations remain readable.
    StructureReview,
    Verification,
    Review,
    Publish,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct Stage1WorkflowNode {
    pub node_id: String,
    pub label: String,
    pub kind: Stage1WorkflowNodeKind,
    pub condition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct Stage1WorkflowEdge {
    pub from_node: String,
    pub to_node: String,
    pub condition: Option<String>,
}

impl Stage1WorkflowPresentation {
    /// Constructs the frozen first-release canvas graph. The caller supplies
    /// the engine/version digest calculated by the actual resource orchestrator.
    #[must_use]
    pub fn standard(engine_id: String, workflow_revision: u64, digest: String) -> Self {
        Self {
            schema_version: RESOURCE_STAGE1_WORKFLOW_SCHEMA_VERSION,
            engine_id,
            workflow_revision,
            digest,
            nodes: vec![
                node(
                    "freeze_inputs",
                    "读取正式资源结构",
                    Stage1WorkflowNodeKind::FreezeInputs,
                    None,
                ),
                node(
                    "boundary",
                    "资源结构判断",
                    Stage1WorkflowNodeKind::Boundary,
                    None,
                ),
                node(
                    "build_research_targets",
                    "建立资源项事实任务",
                    Stage1WorkflowNodeKind::BuildResearchTargets,
                    None,
                ),
                node(
                    "research",
                    "统一事实研究",
                    Stage1WorkflowNodeKind::Research,
                    None,
                ),
                node(
                    "dirty_followup",
                    "全部脏格一次合并补查",
                    Stage1WorkflowNodeKind::DirtyFollowup,
                    Some("存在暂无或不确定字段；仅输入超限时分块"),
                ),
                node(
                    "consistency_review",
                    "统一事实一致性审查",
                    Stage1WorkflowNodeKind::ConsistencyReview,
                    None,
                ),
                node(
                    "classification",
                    "动态最终分类",
                    Stage1WorkflowNodeKind::Classification,
                    None,
                ),
                node(
                    "technical_facts",
                    "按自身后缀采集属性",
                    Stage1WorkflowNodeKind::TechnicalFacts,
                    None,
                ),
                node(
                    "review",
                    "连续资源审查表",
                    Stage1WorkflowNodeKind::Review,
                    None,
                ),
                node(
                    "publish",
                    "批准并写入正式结构与索引",
                    Stage1WorkflowNodeKind::Publish,
                    None,
                ),
            ],
            edges: vec![
                edge("freeze_inputs", "boundary", Some("资源项数为 0")),
                edge(
                    "freeze_inputs",
                    "build_research_targets",
                    Some("资源项数大于 0，跳过结构判断"),
                ),
                edge("boundary", "build_research_targets", Some("结构已写入")),
                edge("build_research_targets", "research", None),
                edge("research", "dirty_followup", Some("存在暂无或不确定字段")),
                edge("research", "consistency_review", Some("没有待补查字段")),
                edge("dirty_followup", "consistency_review", None),
                edge("consistency_review", "classification", None),
                edge("classification", "technical_facts", Some("全部资源项完成")),
                edge("technical_facts", "review", None),
                edge("review", "publish", Some("红格数为 0 且人工批准")),
            ],
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != RESOURCE_STAGE1_WORKFLOW_SCHEMA_VERSION
            || self.workflow_revision == 0
            || self.nodes.is_empty()
            || self.nodes.len() > RESOURCE_STAGE1_WORKFLOW_MAX_NODES
            || self.edges.len() > RESOURCE_STAGE1_WORKFLOW_MAX_EDGES
        {
            return Err(invalid(
                "stage1_workflow_presentation",
                "contains an invalid schema, revision, or graph size",
            ));
        }
        validate_identifier("stage1_workflow_presentation.engine_id", &self.engine_id)?;
        validate_sha256("stage1_workflow_presentation.digest", &self.digest)?;
        let mut node_ids = BTreeSet::new();
        for node in &self.nodes {
            node.validate()?;
            if !node_ids.insert(node.node_id.as_str()) {
                return Err(invalid(
                    "stage1_workflow_presentation.nodes",
                    "must use unique node IDs",
                ));
            }
        }
        let mut edge_keys = BTreeSet::new();
        for edge in &self.edges {
            edge.validate()?;
            if edge.from_node == edge.to_node
                || !node_ids.contains(edge.from_node.as_str())
                || !node_ids.contains(edge.to_node.as_str())
                || !edge_keys.insert((
                    edge.from_node.as_str(),
                    edge.to_node.as_str(),
                    edge.condition.as_deref().unwrap_or_default(),
                ))
            {
                return Err(invalid(
                    "stage1_workflow_presentation.edges",
                    "must link distinct known nodes without duplicates",
                ));
            }
        }
        Ok(())
    }

    #[must_use]
    pub const fn session_stage_for(
        kind: Stage1WorkflowNodeKind,
    ) -> Option<ResourceStage1SessionStage> {
        match kind {
            Stage1WorkflowNodeKind::Boundary => Some(ResourceStage1SessionStage::Boundary),
            Stage1WorkflowNodeKind::StructureReview => {
                Some(ResourceStage1SessionStage::StructureReview)
            }
            Stage1WorkflowNodeKind::Research
            | Stage1WorkflowNodeKind::BuildResearchTargets
            | Stage1WorkflowNodeKind::DirtyFollowup
            | Stage1WorkflowNodeKind::ConsistencyReview
            | Stage1WorkflowNodeKind::Classification
            | Stage1WorkflowNodeKind::TechnicalFacts => Some(ResourceStage1SessionStage::Research),
            Stage1WorkflowNodeKind::Verification => Some(ResourceStage1SessionStage::Verification),
            Stage1WorkflowNodeKind::Review => Some(ResourceStage1SessionStage::Review),
            Stage1WorkflowNodeKind::Publish => Some(ResourceStage1SessionStage::Publishing),
            Stage1WorkflowNodeKind::FreezeInputs => None,
        }
    }
}

impl Stage1WorkflowNode {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_workflow_node.node_id", &self.node_id)?;
        validate_text("stage1_workflow_node.label", &self.label, 128)?;
        if let Some(condition) = &self.condition {
            validate_text("stage1_workflow_node.condition", condition, 512)?;
        }
        Ok(())
    }
}

impl Stage1WorkflowEdge {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("stage1_workflow_edge.from_node", &self.from_node)?;
        validate_identifier("stage1_workflow_edge.to_node", &self.to_node)?;
        if let Some(condition) = &self.condition {
            validate_text("stage1_workflow_edge.condition", condition, 512)?;
        }
        Ok(())
    }
}

fn node(
    node_id: &str,
    label: &str,
    kind: Stage1WorkflowNodeKind,
    condition: Option<&str>,
) -> Stage1WorkflowNode {
    Stage1WorkflowNode {
        node_id: node_id.to_owned(),
        label: label.to_owned(),
        kind,
        condition: condition.map(str::to_owned),
    }
}

fn edge(from_node: &str, to_node: &str, condition: Option<&str>) -> Stage1WorkflowEdge {
    Stage1WorkflowEdge {
        from_node: from_node.to_owned(),
        to_node: to_node.to_owned(),
        condition: condition.map(str::to_owned),
    }
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.chars().count() > maximum_chars || value.contains('\0') {
        return Err(invalid(field, "must be non-empty bounded text without NUL"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn standard_workflow_is_valid_and_non_editable_by_contract_shape() {
        let view = Stage1WorkflowPresentation::standard(
            "resource.stage1_direct".to_owned(),
            1,
            DIGEST.to_owned(),
        );
        view.validate().expect("standard workflow is valid");
        assert_eq!(
            Stage1WorkflowPresentation::session_stage_for(Stage1WorkflowNodeKind::Classification),
            Some(ResourceStage1SessionStage::Research)
        );
        assert!(
            view.nodes
                .iter()
                .all(|node| node.kind != Stage1WorkflowNodeKind::Verification)
        );
    }

    #[test]
    fn workflow_rejects_edges_to_unknown_nodes() {
        let mut view = Stage1WorkflowPresentation::standard(
            "resource.stage1_direct".to_owned(),
            1,
            DIGEST.to_owned(),
        );
        view.edges[0].to_node = "unknown".to_owned();
        assert!(view.validate().is_err());
    }
}
