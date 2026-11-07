use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage3ArgumentBoundaries, ResourceStage3HeadingMatcher, ResourceStage3HeadingRule,
    ResourceStage3InstructionalBoundaries, ResourceStage3LineRange, ResourceStage3Node,
    ResourceStage3NodeKind, ResourceStage3SliceApplyReceipt,
    ResourceStage3SliceClassificationDefinition, ResourceStage3SlicePreviewSummary,
    ResourceStage3SliceToolPlan, ResourceStage3SliceToolPlanKind, ResourceStage3SourceLocator,
};

use super::{Stage3DecodedText, Stage3DomainError, Stage3StructuredDocument, Stage3TextChunk};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3SlicePreview {
    pub summary: ResourceStage3SlicePreviewSummary,
    pub plan: ResourceStage3SliceToolPlan,
    pub structure: Stage3StructuredDocument,
    session_id: String,
    body_artifact_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3AppliedSlices {
    pub structure: Stage3StructuredDocument,
    pub receipt: ResourceStage3SliceApplyReceipt,
}

#[derive(Debug, Clone)]
struct Line<'a> {
    number: u64,
    start: usize,
    content_end: usize,
    end: usize,
    trimmed: &'a str,
    trimmed_start: usize,
    trimmed_end: usize,
}

#[derive(Debug, Clone)]
enum BoundaryRole {
    Generic,
    Structural {
        kind: ResourceStage3NodeKind,
        depth: u8,
        title: String,
    },
    Leaf {
        kind: ResourceStage3NodeKind,
        title: Option<String>,
    },
}

#[derive(Debug, Clone)]
struct Boundary {
    split_start: usize,
    marker_start: usize,
    marker_end: usize,
    role: BoundaryRole,
}

pub fn preview_stage3_slicing(
    session_id: &str,
    body_artifact_id: &str,
    decoded: &Stage3DecodedText,
    definition: &ResourceStage3SliceClassificationDefinition,
    plan: &ResourceStage3SliceToolPlan,
) -> Result<Stage3SlicePreview, Stage3DomainError> {
    if session_id.trim().is_empty() || body_artifact_id.trim().is_empty() {
        return Err(Stage3DomainError::validation(
            "session and cleaned body artifact IDs are required",
        ));
    }
    if decoded.text.is_empty() {
        return Err(Stage3DomainError::validation(
            "a decoded non-empty document is required",
        ));
    }
    definition
        .validate()
        .map_err(|error| Stage3DomainError::validation(error.to_string()))?;
    plan.validate()
        .map_err(|error| Stage3DomainError::validation(error.to_string()))?;
    if definition.classification_id != plan.classification_id
        || definition.tool_kind != plan.tool_kind()
    {
        return Err(Stage3DomainError::validation(
            "classification and slicing tool plan do not match",
        ));
    }

    let structure = match &plan.plan {
        ResourceStage3SliceToolPlanKind::NarrativeHierarchy(narrative) => {
            let lines = lines(&decoded.text)?;
            let mut boundaries = heading_boundaries(&lines, &narrative.heading_rules);
            for line in &lines {
                if narrative
                    .scene_markers
                    .iter()
                    .any(|marker| marker.text.trim() == line.trimmed)
                {
                    boundaries.entry(line.start).or_insert_with(|| Boundary {
                        split_start: line.start,
                        marker_start: line.trimmed_start,
                        marker_end: line.trimmed_end,
                        role: BoundaryRole::Leaf {
                            kind: ResourceStage3NodeKind::Scene,
                            title: Some(line.trimmed.to_owned()),
                        },
                    });
                }
            }
            build_from_boundaries(
                session_id,
                body_artifact_id,
                decoded,
                boundaries,
                ResourceStage3NodeKind::Segment,
            )?
        }
        ResourceStage3SliceToolPlanKind::ArgumentOutline(argument) => match &argument.boundaries {
            ResourceStage3ArgumentBoundaries::Paragraphs => {
                let lines = lines(&decoded.text)?;
                let mut boundaries = heading_boundaries(&lines, &argument.heading_rules);
                let mut previous_blank = true;
                for line in &lines {
                    if line.trimmed.is_empty() {
                        previous_blank = true;
                    } else {
                        if previous_blank {
                            boundaries.entry(line.start).or_insert_with(|| Boundary {
                                split_start: line.start,
                                marker_start: line.trimmed_start,
                                marker_end: line.trimmed_end,
                                role: BoundaryRole::Leaf {
                                    kind: ResourceStage3NodeKind::ArgumentSegment,
                                    title: None,
                                },
                            });
                        }
                        previous_blank = false;
                    }
                }
                build_from_boundaries(
                    session_id,
                    body_artifact_id,
                    decoded,
                    boundaries,
                    ResourceStage3NodeKind::ArgumentSegment,
                )?
            }
            ResourceStage3ArgumentBoundaries::LineRanges { ranges } => {
                build_from_line_ranges(session_id, body_artifact_id, decoded, ranges)?
            }
        },
        ResourceStage3SliceToolPlanKind::InstructionalUnits(instructional) => {
            match &instructional.boundaries {
                ResourceStage3InstructionalBoundaries::Headings => build_from_boundaries(
                    session_id,
                    body_artifact_id,
                    decoded,
                    heading_boundaries(&lines(&decoded.text)?, &instructional.heading_rules),
                    ResourceStage3NodeKind::FunctionalUnit,
                )?,
                ResourceStage3InstructionalBoundaries::LineRanges { ranges } => {
                    build_from_line_ranges(session_id, body_artifact_id, decoded, ranges)?
                }
            }
        }
    };
    validate_stage3_slice_structure(decoded, &structure)?;

    let plan_bytes = serde_json::to_vec(plan)
        .map_err(|_| Stage3DomainError::integrity("cannot encode slicing plan"))?;
    let plan_sha256 = sha256_hex(&plan_bytes);
    let preview_sha256 = preview_digest(
        &definition.classification_id,
        &decoded.normalized_sha256,
        &plan_sha256,
        &structure,
    )?;
    let covered_byte_length = structure.chunks.iter().try_fold(0_u64, |total, chunk| {
        let length = u64::try_from(chunk.text.len())
            .map_err(|_| Stage3DomainError::integrity("slice byte length overflow"))?;
        total
            .checked_add(length)
            .ok_or_else(|| Stage3DomainError::integrity("covered byte length overflow"))
    })?;
    let summary = ResourceStage3SlicePreviewSummary {
        classification_id: definition.classification_id.clone(),
        tool_kind: definition.tool_kind,
        source_sha256: decoded.normalized_sha256.clone(),
        plan_sha256,
        preview_sha256,
        source_byte_length: u64::try_from(decoded.text.len())
            .map_err(|_| Stage3DomainError::integrity("source byte length overflow"))?,
        covered_byte_length,
        node_count: u64::try_from(structure.nodes.len())
            .map_err(|_| Stage3DomainError::integrity("node count overflow"))?,
        slice_count: u64::try_from(structure.chunks.len())
            .map_err(|_| Stage3DomainError::integrity("slice count overflow"))?,
        exact_restoration: true,
    };
    Ok(Stage3SlicePreview {
        summary,
        plan: plan.clone(),
        structure,
        session_id: session_id.to_owned(),
        body_artifact_id: body_artifact_id.to_owned(),
    })
}

pub fn apply_stage3_slice_preview(
    decoded: &Stage3DecodedText,
    definition: &ResourceStage3SliceClassificationDefinition,
    preview: &Stage3SlicePreview,
) -> Result<Stage3AppliedSlices, Stage3DomainError> {
    if decoded.normalized_sha256 != preview.summary.source_sha256 {
        return Err(Stage3DomainError::integrity(
            "source changed after the slicing preview",
        ));
    }
    let replay = preview_stage3_slicing(
        &preview.session_id,
        &preview.body_artifact_id,
        decoded,
        definition,
        &preview.plan,
    )?;
    if replay.summary != preview.summary || replay.structure != preview.structure {
        return Err(Stage3DomainError::integrity(
            "slicing preview does not match deterministic replay",
        ));
    }
    let receipt = ResourceStage3SliceApplyReceipt {
        classification_id: preview.summary.classification_id.clone(),
        source_sha256: preview.summary.source_sha256.clone(),
        plan_sha256: preview.summary.plan_sha256.clone(),
        preview_sha256: preview.summary.preview_sha256.clone(),
        slice_count: preview.summary.slice_count,
    };
    Ok(Stage3AppliedSlices {
        structure: replay.structure,
        receipt,
    })
}

pub fn validate_stage3_slice_structure(
    decoded: &Stage3DecodedText,
    structure: &Stage3StructuredDocument,
) -> Result<(), Stage3DomainError> {
    if structure.nodes.is_empty() || structure.chunks.is_empty() {
        return Err(Stage3DomainError::integrity(
            "slicing produced no nodes or slices",
        ));
    }
    let document_count = structure
        .nodes
        .iter()
        .filter(|node| node.kind == ResourceStage3NodeKind::Document)
        .count();
    if document_count != 1 {
        return Err(Stage3DomainError::integrity(
            "slicing must produce exactly one document root",
        ));
    }
    let mut expected_start = 0_u64;
    for chunk in &structure.chunks {
        chunk
            .node
            .validate()
            .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
        let locator = &chunk.node.source_locator;
        if locator.normalized_start_byte != expected_start
            || locator.normalized_end_byte <= locator.normalized_start_byte
        {
            return Err(Stage3DomainError::integrity(
                "slices contain a gap, overlap, or empty range",
            ));
        }
        let start = usize::try_from(locator.normalized_start_byte)
            .map_err(|_| Stage3DomainError::integrity("slice start exceeds platform range"))?;
        let end = usize::try_from(locator.normalized_end_byte)
            .map_err(|_| Stage3DomainError::integrity("slice end exceeds platform range"))?;
        if decoded.text.get(start..end) != Some(chunk.text.as_str())
            || sha256_hex(chunk.text.as_bytes()) != chunk.node.body_sha256
        {
            return Err(Stage3DomainError::integrity(
                "slice text does not match its source range",
            ));
        }
        expected_start = locator.normalized_end_byte;
    }
    if expected_start != decoded.text.len() as u64 {
        return Err(Stage3DomainError::integrity(
            "slices cannot restore the cleaned source exactly",
        ));
    }
    Ok(())
}

fn heading_boundaries(
    lines: &[Line<'_>],
    rules: &[ResourceStage3HeadingRule],
) -> BTreeMap<usize, Boundary> {
    let mut boundaries = BTreeMap::new();
    for line in lines {
        if line.trimmed.is_empty() {
            continue;
        }
        if let Some(rule) = rules
            .iter()
            .find(|rule| heading_matches(line.trimmed, rule))
        {
            let role = if structural_kind(rule.node_kind) {
                BoundaryRole::Structural {
                    kind: rule.node_kind,
                    depth: rule.hierarchy_depth,
                    title: line.trimmed.to_owned(),
                }
            } else {
                BoundaryRole::Leaf {
                    kind: rule.node_kind,
                    title: Some(line.trimmed.to_owned()),
                }
            };
            boundaries.entry(line.start).or_insert(Boundary {
                split_start: line.start,
                marker_start: line.trimmed_start,
                marker_end: line.trimmed_end,
                role,
            });
        }
    }
    boundaries
}

fn build_from_boundaries(
    session_id: &str,
    body_artifact_id: &str,
    decoded: &Stage3DecodedText,
    mut boundaries: BTreeMap<usize, Boundary>,
    default_leaf_kind: ResourceStage3NodeKind,
) -> Result<Stage3StructuredDocument, Stage3DomainError> {
    if let Some(first_start) = boundaries.keys().next().copied() {
        if first_start > 0 && decoded.text[..first_start].trim().is_empty() {
            if let Some(mut first) = boundaries.remove(&first_start) {
                first.split_start = 0;
                boundaries.insert(0, first);
            }
        }
    }
    boundaries.entry(0).or_insert(Boundary {
        split_start: 0,
        marker_start: 0,
        marker_end: decoded.text.len(),
        role: BoundaryRole::Generic,
    });
    let starts = boundaries.keys().copied().collect::<Vec<_>>();
    let document_id = stable_node_id(
        session_id,
        ResourceStage3NodeKind::Document,
        0,
        decoded.text.len(),
        None,
    );
    let document = make_node(
        session_id,
        body_artifact_id,
        decoded,
        document_id.clone(),
        None,
        ResourceStage3NodeKind::Document,
        0,
        None,
        0,
        decoded.text.len(),
        false,
    )?;
    let mut nodes = vec![document];
    let mut chunks = Vec::with_capacity(starts.len());
    let mut hierarchy: Vec<(u8, String)> = Vec::new();
    let mut ordinal = 1_u64;
    for (index, start) in starts.iter().copied().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(decoded.text.len());
        if start >= end {
            continue;
        }
        let boundary = boundaries
            .get(&start)
            .ok_or_else(|| Stage3DomainError::integrity("slice boundary is missing"))?;
        let (leaf_kind, leaf_title) = match &boundary.role {
            BoundaryRole::Structural { kind, depth, title } => {
                while hierarchy
                    .last()
                    .is_some_and(|(parent_depth, _)| *parent_depth >= *depth)
                {
                    hierarchy.pop();
                }
                let parent = hierarchy
                    .last()
                    .map_or_else(|| document_id.clone(), |(_, id)| id.clone());
                let node_id = stable_node_id(
                    session_id,
                    *kind,
                    boundary.marker_start,
                    boundary.marker_end,
                    Some(title),
                );
                nodes.push(make_node(
                    session_id,
                    body_artifact_id,
                    decoded,
                    node_id.clone(),
                    Some(parent),
                    *kind,
                    ordinal,
                    Some(title.clone()),
                    boundary.marker_start,
                    boundary.marker_end,
                    false,
                )?);
                ordinal = ordinal.saturating_add(1);
                hierarchy.push((*depth, node_id));
                (default_leaf_kind, None)
            }
            BoundaryRole::Leaf { kind, title } => (*kind, title.clone()),
            BoundaryRole::Generic => (default_leaf_kind, None),
        };
        let parent = hierarchy
            .last()
            .map_or_else(|| document_id.clone(), |(_, id)| id.clone());
        let text = decoded.text[start..end].to_owned();
        let node_id = stable_node_id(session_id, leaf_kind, start, end, leaf_title.as_deref());
        let node = make_node(
            session_id,
            body_artifact_id,
            decoded,
            node_id,
            Some(parent),
            leaf_kind,
            ordinal,
            leaf_title,
            start,
            end,
            true,
        )?;
        ordinal = ordinal.saturating_add(1);
        nodes.push(node.clone());
        chunks.push(Stage3TextChunk { node, text });
    }
    Ok(Stage3StructuredDocument { nodes, chunks })
}

fn build_from_line_ranges(
    session_id: &str,
    body_artifact_id: &str,
    decoded: &Stage3DecodedText,
    ranges: &[ResourceStage3LineRange],
) -> Result<Stage3StructuredDocument, Stage3DomainError> {
    let lines = lines(&decoded.text)?;
    let line_count = u64::try_from(lines.len())
        .map_err(|_| Stage3DomainError::integrity("line count overflow"))?;
    let mut expected_line = 1_u64;
    for range in ranges {
        if range.start_line != expected_line || range.end_line > line_count {
            return Err(Stage3DomainError::validation(
                "explicit line ranges must be ordered, contiguous, and within the source",
            ));
        }
        expected_line = range.end_line.saturating_add(1);
    }
    if expected_line != line_count.saturating_add(1) {
        return Err(Stage3DomainError::validation(
            "explicit line ranges must cover every source line",
        ));
    }
    let document_id = stable_node_id(
        session_id,
        ResourceStage3NodeKind::Document,
        0,
        decoded.text.len(),
        None,
    );
    let document = make_node(
        session_id,
        body_artifact_id,
        decoded,
        document_id.clone(),
        None,
        ResourceStage3NodeKind::Document,
        0,
        None,
        0,
        decoded.text.len(),
        false,
    )?;
    let mut nodes = vec![document];
    let mut chunks = Vec::with_capacity(ranges.len());
    for (index, range) in ranges.iter().enumerate() {
        let start_index = usize::try_from(range.start_line - 1)
            .map_err(|_| Stage3DomainError::validation("line range start is too large"))?;
        let end_index = usize::try_from(range.end_line - 1)
            .map_err(|_| Stage3DomainError::validation("line range end is too large"))?;
        let start = lines[start_index].start;
        let end = lines[end_index].end;
        let text = decoded.text[start..end].to_owned();
        let node_id = stable_node_id(
            session_id,
            range.node_kind,
            start,
            end,
            range.title.as_deref(),
        );
        let ordinal = u64::try_from(index + 1)
            .map_err(|_| Stage3DomainError::integrity("slice ordinal overflow"))?;
        let node = make_node(
            session_id,
            body_artifact_id,
            decoded,
            node_id,
            Some(document_id.clone()),
            range.node_kind,
            ordinal,
            range.title.clone(),
            start,
            end,
            true,
        )?;
        nodes.push(node.clone());
        chunks.push(Stage3TextChunk { node, text });
    }
    Ok(Stage3StructuredDocument { nodes, chunks })
}

#[allow(clippy::too_many_arguments)]
fn make_node(
    session_id: &str,
    body_artifact_id: &str,
    decoded: &Stage3DecodedText,
    node_id: String,
    parent_node_id: Option<String>,
    kind: ResourceStage3NodeKind,
    ordinal: u64,
    title: Option<String>,
    start: usize,
    end: usize,
    retrievable: bool,
) -> Result<ResourceStage3Node, Stage3DomainError> {
    let node = ResourceStage3Node {
        node_id,
        session_id: session_id.to_owned(),
        parent_node_id,
        kind,
        ordinal,
        title,
        source_locator: locator(decoded, start, end)?,
        body_artifact_id: body_artifact_id.to_owned(),
        body_sha256: sha256_hex(&decoded.text.as_bytes()[start..end]),
        analysis_revision: None,
        retrievable,
    };
    node.validate()
        .map_err(|error| Stage3DomainError::integrity(error.to_string()))?;
    Ok(node)
}

fn heading_matches(line: &str, rule: &ResourceStage3HeadingRule) -> bool {
    if line.chars().count() > usize::from(rule.max_title_chars) {
        return false;
    }
    match &rule.matcher {
        ResourceStage3HeadingMatcher::LiteralPrefix { prefix } => line.starts_with(prefix),
        ResourceStage3HeadingMatcher::WrappedOrdinal { prefix, units } => {
            line.starts_with(prefix)
                && units.iter().any(|unit| {
                    line[prefix.len()..]
                        .find(unit)
                        .is_some_and(|offset| offset > 0)
                })
        }
        ResourceStage3HeadingMatcher::MarkdownLevel { level } => {
            let count = line.bytes().take_while(|byte| *byte == b'#').count();
            count == usize::from(*level)
                && line
                    .as_bytes()
                    .get(count)
                    .is_some_and(u8::is_ascii_whitespace)
        }
        ResourceStage3HeadingMatcher::DecimalOutline { depth } => {
            let token = line
                .split_once(char::is_whitespace)
                .map_or(line, |(token, _)| token)
                .trim_end_matches('.');
            let parts = token.split('.').collect::<Vec<_>>();
            parts.len() == usize::from(*depth)
                && parts
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        }
    }
}

fn structural_kind(kind: ResourceStage3NodeKind) -> bool {
    matches!(
        kind,
        ResourceStage3NodeKind::Part
            | ResourceStage3NodeKind::Volume
            | ResourceStage3NodeKind::Chapter
            | ResourceStage3NodeKind::Section
            | ResourceStage3NodeKind::Outline
    )
}

fn lines(text: &str) -> Result<Vec<Line<'_>>, Stage3DomainError> {
    let mut result = Vec::new();
    let mut start = 0_usize;
    for (index, segment) in text.split_inclusive('\n').enumerate() {
        let end = start + segment.len();
        let content_end = if segment.ends_with('\n') {
            end - 1
        } else {
            end
        };
        let (trimmed_start, trimmed_end) = trim_byte_range(text, start, content_end);
        result.push(Line {
            number: u64::try_from(index + 1)
                .map_err(|_| Stage3DomainError::integrity("line number overflow"))?,
            start,
            content_end,
            end,
            trimmed: &text[trimmed_start..trimmed_end],
            trimmed_start,
            trimmed_end,
        });
        start = end;
    }
    if result.is_empty() {
        return Err(Stage3DomainError::validation("source has no lines"));
    }
    debug_assert!(
        result
            .iter()
            .enumerate()
            .all(|(index, line)| line.number == index as u64 + 1 && line.content_end <= line.end)
    );
    Ok(result)
}

fn trim_byte_range(text: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end {
        let Some(character) = text[start..end].chars().next() else {
            break;
        };
        if !character.is_whitespace() {
            break;
        }
        start += character.len_utf8();
    }
    while start < end {
        let Some(character) = text[start..end].chars().next_back() else {
            break;
        };
        if !character.is_whitespace() {
            break;
        }
        end -= character.len_utf8();
    }
    (start, end)
}

fn locator(
    decoded: &Stage3DecodedText,
    start: usize,
    end: usize,
) -> Result<ResourceStage3SourceLocator, Stage3DomainError> {
    let (original_start_byte, original_end_byte) = decoded
        .original_range(start as u64, end as u64)
        .ok_or_else(|| Stage3DomainError::integrity("source locator cannot map original bytes"))?;
    Ok(ResourceStage3SourceLocator {
        normalized_start_byte: start as u64,
        normalized_end_byte: end as u64,
        start_line: decoded.line_for_offset(start as u64),
        end_line: decoded.line_for_offset((end - 1) as u64),
        original_start_byte: Some(original_start_byte),
        original_end_byte: Some(original_end_byte),
    })
}

fn stable_node_id(
    session_id: &str,
    kind: ResourceStage3NodeKind,
    start: usize,
    end: usize,
    title: Option<&str>,
) -> String {
    let payload = format!(
        "{session_id}|{kind:?}|{start}|{end}|{}",
        title.unwrap_or("")
    );
    format!("stage3-node-{}", &sha256_hex(payload.as_bytes())[..24])
}

fn preview_digest(
    classification_id: &str,
    source_sha256: &str,
    plan_sha256: &str,
    structure: &Stage3StructuredDocument,
) -> Result<String, Stage3DomainError> {
    #[derive(Serialize)]
    struct SliceDigest<'a> {
        node_id: &'a str,
        body_sha256: &'a str,
        start: u64,
        end: u64,
    }
    #[derive(Serialize)]
    struct PreviewDigest<'a> {
        classification_id: &'a str,
        source_sha256: &'a str,
        plan_sha256: &'a str,
        nodes: &'a [ResourceStage3Node],
        slices: Vec<SliceDigest<'a>>,
    }
    let slices = structure
        .chunks
        .iter()
        .map(|chunk| SliceDigest {
            node_id: &chunk.node.node_id,
            body_sha256: &chunk.node.body_sha256,
            start: chunk.node.source_locator.normalized_start_byte,
            end: chunk.node.source_locator.normalized_end_byte,
        })
        .collect();
    let bytes = serde_json::to_vec(&PreviewDigest {
        classification_id,
        source_sha256,
        plan_sha256,
        nodes: &structure.nodes,
        slices,
    })
    .map_err(|_| Stage3DomainError::integrity("cannot encode slicing preview"))?;
    Ok(sha256_hex(&bytes))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage3::{
        RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES, builtin_stage3_slice_classifications,
        decode_stage3_text,
    };
    use yichen_contracts::{
        RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID,
        RESOURCE_STAGE3_INSTRUCTIONAL_CLASSIFICATION_ID,
        RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID, ResourceBoundaryKind,
        ResourceStage3ArgumentSlicePlan, ResourceStage3ExactLineMarker,
        ResourceStage3InstructionalSlicePlan, ResourceStage3NarrativeSlicePlan,
    };

    fn decoded(text: &str) -> Stage3DecodedText {
        decode_stage3_text(
            "source.txt",
            ResourceBoundaryKind::SingleFile,
            text.as_bytes(),
            RESOURCE_STAGE3_DEFAULT_MAX_SOURCE_BYTES,
        )
        .expect("decoded")
    }

    fn definition(id: &str) -> ResourceStage3SliceClassificationDefinition {
        builtin_stage3_slice_classifications()
            .into_iter()
            .find(|definition| definition.classification_id == id)
            .expect("builtin definition")
    }

    fn ordinal(
        rule_id: &str,
        kind: ResourceStage3NodeKind,
        depth: u8,
        unit: &str,
    ) -> ResourceStage3HeadingRule {
        ResourceStage3HeadingRule {
            rule_id: rule_id.to_owned(),
            node_kind: kind,
            hierarchy_depth: depth,
            max_title_chars: 80,
            matcher: ResourceStage3HeadingMatcher::WrappedOrdinal {
                prefix: "第".to_owned(),
                units: vec![unit.to_owned()],
            },
        }
    }

    #[test]
    fn narrative_tool_uses_volume_chapter_and_exact_scene_markers() {
        let source =
            decoded("第一卷 起点\n第一章 相遇\n正文一。\n***\n正文二。\n第二章 离开\n正文三。");
        let definition = definition(RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID);
        let plan = ResourceStage3SliceToolPlan {
            classification_id: definition.classification_id.clone(),
            plan: ResourceStage3SliceToolPlanKind::NarrativeHierarchy(
                ResourceStage3NarrativeSlicePlan {
                    heading_rules: vec![
                        ordinal("volume", ResourceStage3NodeKind::Volume, 1, "卷"),
                        ordinal("chapter", ResourceStage3NodeKind::Chapter, 2, "章"),
                    ],
                    scene_markers: vec![ResourceStage3ExactLineMarker {
                        marker_id: "scene".to_owned(),
                        text: "***".to_owned(),
                    }],
                },
            ),
        };
        let preview = preview_stage3_slicing("session", "clean-copy", &source, &definition, &plan)
            .expect("narrative preview");
        assert!(
            preview
                .structure
                .nodes
                .iter()
                .any(|node| node.kind == ResourceStage3NodeKind::Volume)
        );
        assert!(
            preview
                .structure
                .nodes
                .iter()
                .any(|node| node.kind == ResourceStage3NodeKind::Chapter)
        );
        assert!(
            preview
                .structure
                .chunks
                .iter()
                .any(|chunk| chunk.node.kind == ResourceStage3NodeKind::Scene)
        );
        assert_eq!(
            preview
                .structure
                .chunks
                .iter()
                .map(|chunk| chunk.text.as_str())
                .collect::<String>(),
            source.text
        );
        apply_stage3_slice_preview(&source, &definition, &preview).expect("narrative apply");
    }

    #[test]
    fn argument_tool_slices_outline_and_argument_paragraphs_without_byte_limits() {
        let source = decoded(
            "1 Introduction\nOpening claim.\n\nEvidence paragraph.\n\n1.1 Limits\nLimit argument.",
        );
        let definition = definition(RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID);
        let plan = ResourceStage3SliceToolPlan {
            classification_id: definition.classification_id.clone(),
            plan: ResourceStage3SliceToolPlanKind::ArgumentOutline(
                ResourceStage3ArgumentSlicePlan {
                    heading_rules: vec![
                        ResourceStage3HeadingRule {
                            rule_id: "h1".to_owned(),
                            node_kind: ResourceStage3NodeKind::Outline,
                            hierarchy_depth: 1,
                            max_title_chars: 120,
                            matcher: ResourceStage3HeadingMatcher::DecimalOutline { depth: 1 },
                        },
                        ResourceStage3HeadingRule {
                            rule_id: "h2".to_owned(),
                            node_kind: ResourceStage3NodeKind::Section,
                            hierarchy_depth: 2,
                            max_title_chars: 120,
                            matcher: ResourceStage3HeadingMatcher::DecimalOutline { depth: 2 },
                        },
                    ],
                    boundaries: ResourceStage3ArgumentBoundaries::Paragraphs,
                },
            ),
        };
        let preview = preview_stage3_slicing("session", "clean-copy", &source, &definition, &plan)
            .expect("argument preview");
        assert!(
            preview
                .structure
                .nodes
                .iter()
                .any(|node| node.kind == ResourceStage3NodeKind::Outline)
        );
        assert!(preview.structure.chunks.len() >= 3);
        assert!(
            preview
                .structure
                .chunks
                .iter()
                .all(|chunk| chunk.node.kind == ResourceStage3NodeKind::ArgumentSegment)
        );
        assert_eq!(
            preview.summary.covered_byte_length,
            source.text.len() as u64
        );
    }

    #[test]
    fn instructional_line_ranges_must_cover_and_restore_every_line() {
        let source = decoded("Overview\nRule A\nRule detail\nStep 1\nStep 2\nQ: Why?\nA: Because.");
        let definition = definition(RESOURCE_STAGE3_INSTRUCTIONAL_CLASSIFICATION_ID);
        let ranges = vec![
            ResourceStage3LineRange {
                start_line: 1,
                end_line: 1,
                node_kind: ResourceStage3NodeKind::FunctionalUnit,
                title: Some("Overview".to_owned()),
            },
            ResourceStage3LineRange {
                start_line: 2,
                end_line: 3,
                node_kind: ResourceStage3NodeKind::RuleUnit,
                title: Some("Rule A".to_owned()),
            },
            ResourceStage3LineRange {
                start_line: 4,
                end_line: 5,
                node_kind: ResourceStage3NodeKind::ProcedureUnit,
                title: Some("Steps".to_owned()),
            },
            ResourceStage3LineRange {
                start_line: 6,
                end_line: 7,
                node_kind: ResourceStage3NodeKind::FaqUnit,
                title: Some("FAQ".to_owned()),
            },
        ];
        let plan = ResourceStage3SliceToolPlan {
            classification_id: definition.classification_id.clone(),
            plan: ResourceStage3SliceToolPlanKind::InstructionalUnits(
                ResourceStage3InstructionalSlicePlan {
                    heading_rules: Vec::new(),
                    boundaries: ResourceStage3InstructionalBoundaries::LineRanges {
                        ranges: ranges.clone(),
                    },
                },
            ),
        };
        let preview = preview_stage3_slicing("session", "clean-copy", &source, &definition, &plan)
            .expect("manual preview");
        assert_eq!(preview.structure.chunks.len(), 4);
        assert_eq!(
            preview
                .structure
                .chunks
                .iter()
                .map(|chunk| chunk.text.as_str())
                .collect::<String>(),
            source.text
        );

        let mut incomplete = plan;
        let ResourceStage3SliceToolPlanKind::InstructionalUnits(plan) = &mut incomplete.plan else {
            unreachable!();
        };
        plan.boundaries = ResourceStage3InstructionalBoundaries::LineRanges {
            ranges: ranges[..3].to_vec(),
        };
        assert!(
            preview_stage3_slicing("session", "clean-copy", &source, &definition, &incomplete)
                .is_err()
        );
    }

    #[test]
    fn apply_rejects_source_change_after_preview() {
        let source = decoded("One paragraph.");
        let changed = decoded("Changed paragraph.");
        let definition = definition(RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID);
        let plan = ResourceStage3SliceToolPlan {
            classification_id: definition.classification_id.clone(),
            plan: ResourceStage3SliceToolPlanKind::ArgumentOutline(
                ResourceStage3ArgumentSlicePlan {
                    heading_rules: Vec::new(),
                    boundaries: ResourceStage3ArgumentBoundaries::Paragraphs,
                },
            ),
        };
        let preview = preview_stage3_slicing("session", "clean-copy", &source, &definition, &plan)
            .expect("preview");
        assert!(apply_stage3_slice_preview(&changed, &definition, &preview).is_err());
    }
}
