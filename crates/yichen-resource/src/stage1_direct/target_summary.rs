//! Safe, minimal target text for a direct Stage 1 research or verification
//! prompt.
//!
//! The summary is deliberately independent of a live session and contains no
//! source-node reference, filesystem reference, fence, owner, or run data.

use yichen_contracts::{
    ResourceStage1PendingFactTarget, ResourceStage1PendingResource,
    ResourceStage1PendingResourceRelation,
};

use super::errors::{error, error_at};
use super::{Stage1DirectError, Stage1DirectErrorKind};

/// Creates the concise Chinese target description used by B/C prompts. The
/// target is linked only through the candidate's stable ID and target kind;
/// no session object or source location is needed to render this text.
pub fn build_stage1_direct_target_summary(
    package_name: &str,
    candidate: &ResourceStage1PendingResource,
    target: &ResourceStage1PendingFactTarget,
) -> Result<String, Stage1DirectError> {
    candidate
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidPolicy))?;
    target
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::TargetMismatch))?;
    if candidate.candidate_id != target.target_id || candidate.target_kind != target.target_kind {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }

    let package_name = normalize_safe_text(package_name, "package_name")?;
    let mechanical_label =
        normalize_safe_text(&candidate.mechanical_label, "candidate.mechanical_label")?;
    let containing_group = candidate
        .containing_group
        .as_deref()
        .map(|value| normalize_safe_text(value, "candidate.containing_group"))
        .transpose()?;

    let mut lines = vec![
        format!("资源包：{package_name}"),
        format!("资源项：{mechanical_label}"),
        format!("关系：{}", relation_label(candidate.relation)),
    ];
    if let Some(containing_group) = containing_group {
        lines.push(format!("所属组：{containing_group}"));
    }
    Ok(lines.join("\n"))
}

fn relation_label(relation: ResourceStage1PendingResourceRelation) -> &'static str {
    match relation {
        ResourceStage1PendingResourceRelation::Standalone => "独立资源",
        ResourceStage1PendingResourceRelation::Primary => "主要资源",
        ResourceStage1PendingResourceRelation::Attachment => "附属资源",
    }
}

fn normalize_safe_text(value: &str, field: &str) -> Result<String, Stage1DirectError> {
    if value.contains('\0') {
        return Err(error_at(Stage1DirectErrorKind::InvalidPolicy, field));
    }
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() || contains_absolute_path_style(&normalized) {
        return Err(error_at(Stage1DirectErrorKind::InvalidPolicy, field));
    }
    Ok(normalized)
}

/// Rejects root-relative, UNC, and drive-rooted text while leaving ordinary
/// names such as `AC/DC` or `C: The Movie` intact.
fn contains_absolute_path_style(value: &str) -> bool {
    let bytes = value.as_bytes();
    if value.starts_with('/') || value.starts_with('\\') {
        return true;
    }
    if bytes.windows(3).any(|window| {
        window[0].is_ascii_alphabetic() && window[1] == b':' && matches!(window[2], b'/' | b'\\')
    }) {
        return true;
    }

    let mut at_path_boundary = true;
    for character in value.chars() {
        if at_path_boundary && matches!(character, '/' | '\\') {
            return true;
        }
        at_path_boundary =
            character.is_whitespace() || matches!(character, '(' | '[' | '{' | '\"' | '\'');
    }
    false
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceStage1PendingResource, ResourceStage1PendingResourceRelation,
        ResourceStage1PendingResourceTargetKind, ResourceStage1PendingResourceVersionState,
        ResourceStage1ResearchStatus, ResourceStage1VerificationStatus,
    };

    use super::*;
    use crate::stage1_direct::test_fixtures;

    fn candidate() -> ResourceStage1PendingResource {
        ResourceStage1PendingResource {
            session_id: "session_1".to_owned(),
            generation: 1,
            candidate_id: "target_1".to_owned(),
            draft_revision: 1,
            version_state: ResourceStage1PendingResourceVersionState::Confirmed,
            target_kind: ResourceStage1PendingResourceTargetKind::Package,
            parent_candidate_id: None,
            mechanical_label: "艾尔登法环 原声带".to_owned(),
            relation: ResourceStage1PendingResourceRelation::Standalone,
            containing_group: Some("游戏音乐".to_owned()),
            source_node_refs: vec!["private_source_node_17".to_owned()],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: yichen_contracts::ResourceStage1BoundaryState::Ready,
            boundary_note: None,
            source_fence_sha256: test_fixtures::digest('a'),
            schema_id: "schema_1".to_owned(),
            schema_version: 1,
            writer_run_id: "run_1".to_owned(),
            writer_revision: 1,
            row_sha256: test_fixtures::digest('b'),
        }
    }

    fn target() -> ResourceStage1PendingFactTarget {
        test_fixtures::target(
            ResourceStage1ResearchStatus::Queued,
            ResourceStage1VerificationStatus::NotStarted,
        )
    }

    #[test]
    fn summary_uses_only_safe_business_labels() {
        let summary = build_stage1_direct_target_summary("艾尔登法环 OST", &candidate(), &target())
            .expect("summary");
        assert!(summary.contains("资源包：艾尔登法环 OST"));
        assert!(summary.contains("资源项：艾尔登法环 原声带"));
        assert!(summary.contains("关系：独立资源"));
        assert!(summary.contains("所属组：游戏音乐"));
        assert!(!summary.contains("private_source_node_17"));
        assert!(!summary.contains("source_node_refs"));
    }

    #[test]
    fn summary_rejects_mismatched_target_or_absolute_path_text() {
        let candidate = candidate();
        let mut mismatched_target = target();
        mismatched_target.target_id = "another_target".to_owned();
        let error =
            build_stage1_direct_target_summary("艾尔登法环 OST", &candidate, &mismatched_target)
                .expect_err("mismatched candidate and target must not be summarized");
        assert_eq!(error.kind(), Stage1DirectErrorKind::TargetMismatch);

        let mut unsafe_candidate = candidate;
        unsafe_candidate.mechanical_label = r"C:\\private\\track.mp3".to_owned();
        let error =
            build_stage1_direct_target_summary("艾尔登法环 OST", &unsafe_candidate, &target())
                .expect_err("absolute path text must not enter a prompt summary");
        assert_eq!(error.kind(), Stage1DirectErrorKind::InvalidPolicy);
    }
}
