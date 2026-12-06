use yichen_contracts::{
    RESOURCE_STAGE3_INSTRUCTIONAL_CLASSIFICATION_ID, ResourceStage3InstructionalBoundaries,
    ResourceStage3InstructionalSlicePlan, ResourceStage3LineRange, ResourceStage3Node,
    ResourceStage3NodeKind, ResourceStage3SliceToolPlan, ResourceStage3SliceToolPlanKind,
};

use super::{
    Stage3DecodedText, Stage3DomainError, apply_stage3_slice_preview,
    builtin_stage3_slice_classifications, preview_stage3_slicing,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3TextChunk {
    pub node: ResourceStage3Node,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3StructuredDocument {
    pub nodes: Vec<ResourceStage3Node>,
    pub chunks: Vec<Stage3TextChunk>,
}

/// Compatibility entry for callers that have not selected a classification
/// yet. It performs one explicit whole-document line-range slice. It never
/// guesses headings and never falls back to byte-sized chunking.
pub fn build_stage3_structure(
    session_id: &str,
    body_artifact_id: &str,
    decoded: &Stage3DecodedText,
) -> Result<Stage3StructuredDocument, Stage3DomainError> {
    let definition = builtin_stage3_slice_classifications()
        .into_iter()
        .find(|definition| {
            definition.classification_id == RESOURCE_STAGE3_INSTRUCTIONAL_CLASSIFICATION_ID
        })
        .ok_or_else(|| Stage3DomainError::integrity("instructional classification is missing"))?;
    let line_count = u64::try_from(decoded.line_start_bytes.len())
        .map_err(|_| Stage3DomainError::integrity("line count exceeds the supported range"))?;
    let plan = ResourceStage3SliceToolPlan {
        classification_id: definition.classification_id.clone(),
        plan: ResourceStage3SliceToolPlanKind::InstructionalUnits(
            ResourceStage3InstructionalSlicePlan {
                heading_rules: Vec::new(),
                boundaries: ResourceStage3InstructionalBoundaries::LineRanges {
                    ranges: vec![ResourceStage3LineRange {
                        start_line: 1,
                        end_line: line_count,
                        node_kind: ResourceStage3NodeKind::FunctionalUnit,
                        title: None,
                    }],
                },
            },
        ),
    };
    let preview =
        preview_stage3_slicing(session_id, body_artifact_id, decoded, &definition, &plan)?;
    Ok(apply_stage3_slice_preview(decoded, &definition, &preview)?.structure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage3::{RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES, decode_stage3_text};
    use yichen_contracts::ResourceBoundaryKind;

    #[test]
    fn compatibility_path_is_one_exact_slice_without_heading_guesses() {
        let decoded = decode_stage3_text(
            "book.txt",
            ResourceBoundaryKind::SingleFile,
            "第一章 标题\n正文。\n\n第二章 标题\n正文。".as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded");
        let structured = build_stage3_structure("session-1", "artifact-1", &decoded)
            .expect("conservative structure");
        assert_eq!(structured.chunks.len(), 1);
        assert_eq!(structured.chunks[0].text, decoded.text);
        assert_eq!(
            structured.chunks[0].node.kind,
            ResourceStage3NodeKind::FunctionalUnit
        );
    }
}
