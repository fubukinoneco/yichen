use yichen_contracts::{
    ResourceParseArtifactWriteRequest, ResourceTextParseRunRequest, ResourceTextParseRunResult,
    TraceContext, XingshiNodeExecutionRequest, XingshiNodeExecutionStatus,
};
use yichen_files::FileAccessScope;
use yichen_resource::{ResourceParseArtifactService, ResourceTextSourceService};

use crate::beichen::XingshiNodeRuntimePort;
use crate::ipc::{random_hex, unix_time_ms};

pub const RESOURCE_TEXT_PARSE_RUN_COMMAND: &str = "resource.text_parse_run";

pub fn run(
    request: &ResourceTextParseRunRequest,
    person_id: &str,
    workspace_id: &str,
    trace: &TraceContext,
    beichen: &dyn XingshiNodeRuntimePort,
    sources: &ResourceTextSourceService,
    artifacts: &ResourceParseArtifactService,
) -> Result<ResourceTextParseRunResult, &'static str> {
    request
        .validate()
        .map_err(|_| "resource.text_parse_invalid")?;
    let now = unix_time_ms()?;
    let scope = FileAccessScope::new(person_id.to_owned(), None)
        .map_err(|_| "resource.text_parse_scope_invalid")?;
    let source = sources
        .read_primary(
            request.resource_id,
            request.expected_credential_revision,
            &request.policy,
            &scope,
            now,
        )
        .map_err(|_| "resource.text_parse_read_failed")?;
    let run_id = format!("resource-text-parse-{}", random_hex(12)?);
    let mut segments = Vec::with_capacity(source.chunks.len());
    for (index, chunk) in source.chunks.iter().enumerate() {
        let execution = beichen
            .execute_xingshi_node(
                trace,
                &XingshiNodeExecutionRequest {
                    graph_id: request.graph_id.clone(),
                    node_id: request.node_id.clone(),
                    capability_id: "xsy.text.segment".to_owned(),
                    task_id: format!("{run_id}-{index}"),
                    actor_id: person_id.to_owned(),
                    workspace_id: workspace_id.to_owned(),
                    arguments: serde_json::json!({
                        "source_ref": chunk.source_ref,
                        "offset_bytes": chunk.offset_bytes,
                        "text": chunk.text,
                    }),
                },
            )
            .map_err(|_| "resource.text_parse_node_failed")?;
        if execution.status != XingshiNodeExecutionStatus::Succeeded {
            return Err("resource.text_parse_node_blocked");
        }
        let segment = execution
            .output
            .as_ref()
            .filter(|value| value.get("success").and_then(serde_json::Value::as_bool) == Some(true))
            .and_then(|value| value.get("segment"))
            .filter(|value| segment_matches_source(value, chunk))
            .cloned()
            .ok_or("resource.text_parse_output_invalid")?;
        segments.push(segment);
    }
    if segments.is_empty() {
        return Err("resource.text_parse_empty");
    }
    let segment_count = segments.len() as u32;
    let document = serde_json::json!({
        "schema_id": "yichen.xingshi.resource_text_segments",
        "schema_version": 1,
        "resource_id": source.resource_id,
        "credential_revision": source.credential_revision,
        "source_ref": source.source_ref.clone(),
        "media_type": source.media_type.clone(),
        "graph_id": request.graph_id,
        "node_id": request.node_id,
        "run_id": run_id,
        "bytes_read": source.bytes_read,
        "segments": segments,
        "created_at_unix_ms": now,
    });
    let bytes =
        serde_json::to_vec_pretty(&document).map_err(|_| "resource.text_parse_encode_failed")?;
    let written = artifacts
        .write(
            &ResourceParseArtifactWriteRequest {
                resource_id: request.resource_id,
                expected_credential_revision: request.expected_credential_revision,
                artifact_id: request.artifact_id.clone(),
                relative_ref: request.artifact_relative_ref.clone(),
                display_name: request.artifact_display_name.clone(),
                relation_type: "xingshi.parse.text_segments".to_owned(),
                media_type: "application/json".to_owned(),
                schema_ref: Some("yichen.xingshi.resource_text_segments.v1".to_owned()),
                source_refs: vec![source.source_ref],
                bytes,
            },
            &scope,
            now,
        )
        .map_err(|_| "resource.text_parse_artifact_failed")?;
    let result = ResourceTextParseRunResult {
        resource_id: request.resource_id,
        credential_revision: written.credential_revision,
        artifact_ref: written.relative_ref,
        segment_count,
        bytes_read: source.bytes_read,
    };
    result
        .validate()
        .map_err(|_| "resource.text_parse_result_invalid")?;
    Ok(result)
}

fn segment_matches_source(
    value: &serde_json::Value,
    source: &yichen_resource::ResourceTextChunk,
) -> bool {
    value.get("source_ref").and_then(serde_json::Value::as_str) == Some(source.source_ref.as_str())
        && value
            .get("start_offset_bytes")
            .and_then(serde_json::Value::as_u64)
            == Some(source.offset_bytes)
        && value.get("text").and_then(serde_json::Value::as_str) == Some(source.text.as_str())
        && value
            .get("end_offset_bytes")
            .and_then(serde_json::Value::as_u64)
            == source.offset_bytes.checked_add(source.text.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_segment_must_preserve_the_exact_source_anchor_and_text() {
        let source = yichen_resource::ResourceTextChunk {
            source_ref: "book.txt".to_owned(),
            offset_bytes: 9,
            text: "正文".to_owned(),
        };
        let valid = serde_json::json!({
            "source_ref": "book.txt",
            "start_offset_bytes": 9,
            "end_offset_bytes": 15,
            "text": "正文",
        });
        assert!(segment_matches_source(&valid, &source));
        let mut changed = valid;
        changed["text"] = serde_json::Value::String("替换".to_owned());
        assert!(!segment_matches_source(&changed, &source));
    }
}
