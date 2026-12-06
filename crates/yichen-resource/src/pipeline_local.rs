use std::collections::BTreeSet;

use serde_json::{Value, json};
use yichen_contracts::{
    ResourceIndexPipelineCompiledField, ResourceIndexPipelineCompiledStep,
    ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineNodeKind,
    ResourceManagerFactCompleteness, ResourceManagerResourceItem, ResourceManagerTechnicalFacet,
};

use crate::pipeline_field_io::{ResourceIndexFieldValue, ResourceIndexFieldValueStatus};

/// Projects only facts already present in the bounded resource-item snapshot.
/// Unsupported or ambiguous fields stay explicitly unknown.
#[must_use]
pub fn project_local_pipeline_field_value(
    step: &ResourceIndexPipelineCompiledStep,
    compiled: &ResourceIndexPipelineCompiledField,
    item: &ResourceManagerResourceItem,
) -> ResourceIndexFieldValue {
    let field_id = compiled.field.field_id.as_str();
    let values = match (step.kind, step.operation.as_str()) {
        (
            ResourceIndexPipelineNodeKind::Policy,
            "resource.index.enforce_static_software_boundary",
        ) if field_id == "software.static_inspection_status" => {
            // This proves how the probe was performed, not that an untrusted
            // resource is safe or that every possible fact was discovered.
            vec![Value::String("static_read_only".to_owned())]
        }
        (ResourceIndexPipelineNodeKind::Script, "resource.index.probe_document_local_facts") => {
            document_values(field_id, compiled.field.cardinality, item)
        }
        (ResourceIndexPipelineNodeKind::Script, "resource.index.probe_audio_local_facts") => {
            audio_probe_values(field_id, compiled.field.cardinality, item)
        }
        (
            ResourceIndexPipelineNodeKind::Script,
            "resource.index.normalize_embedded_music_metadata",
        ) => audio_normalization_values(field_id, item),
        (ResourceIndexPipelineNodeKind::Script, "resource.index.probe_software_local_facts") => {
            software_values(field_id, compiled.field.cardinality, item)
        }
        (ResourceIndexPipelineNodeKind::Script, operation)
            if matches!(
                operation,
                "resource.index.probe_image_local_facts" | "resource.index.probe_video_local_facts"
            ) && field_id.ends_with(".technical_profile") =>
        {
            visual_profile_values(operation, item)
        }
        _ => Vec::new(),
    };
    let values = if values.len() >= usize::from(compiled.field.minimum_values)
        && values.len() <= usize::from(compiled.field.maximum_values)
    {
        values
    } else {
        Vec::new()
    };
    ResourceIndexFieldValue {
        field_id: compiled.field.field_id.clone(),
        status: if values.is_empty() {
            ResourceIndexFieldValueStatus::Unknown
        } else {
            ResourceIndexFieldValueStatus::Known
        },
        values,
        evidence_urls: Vec::new(),
    }
}

fn document_values(
    field_id: &str,
    cardinality: ResourceIndexPipelineFieldCardinality,
    item: &ResourceManagerResourceItem,
) -> Vec<Value> {
    match field_id {
        "document.detected_formats" => detected_format_values(item, cardinality),
        "document.file_format" => document_format_values(item),
        "document.total_size_bytes" => vec![Value::from(item.script_facts.total_size_bytes)],
        "document.modified_at_unix_ms" => optional_u64(item.script_facts.modified_at_unix_ms),
        "document.page_count" => single_document_page_count(item),
        "document.encrypted" => single_document_encryption(item),
        _ => Vec::new(),
    }
}

fn audio_probe_values(
    field_id: &str,
    cardinality: ResourceIndexPipelineFieldCardinality,
    item: &ResourceManagerResourceItem,
) -> Vec<Value> {
    match field_id {
        "music.detected_formats" => detected_format_values(item, cardinality),
        "music.total_size_bytes" => vec![Value::from(item.script_facts.total_size_bytes)],
        "music.modified_at_unix_ms" => optional_u64(item.script_facts.modified_at_unix_ms),
        "music.duration_seconds" => {
            if item.script_facts.completeness != ResourceManagerFactCompleteness::Complete {
                return Vec::new();
            }
            let durations = item
                .script_facts
                .facets
                .iter()
                .filter_map(|facet| {
                    let ResourceManagerTechnicalFacet::Audio { duration_ms, .. } = facet else {
                        return None;
                    };
                    *duration_ms
                })
                .collect::<Vec<_>>();
            if durations.len() == 1 && durations[0] <= 1_000_000_000_000_000_000 {
                vec![json!(durations[0] as f64 / 1_000.0)]
            } else {
                Vec::new()
            }
        }
        "music.codec"
            if item.script_facts.completeness == ResourceManagerFactCompleteness::Complete =>
        {
            one_string(item.script_facts.facets.iter().filter_map(|facet| {
                let ResourceManagerTechnicalFacet::Audio { codec, .. } = facet else {
                    return None;
                };
                codec.clone()
            }))
        }
        _ => Vec::new(),
    }
}

fn audio_normalization_values(field_id: &str, item: &ResourceManagerResourceItem) -> Vec<Value> {
    if field_id != "music.audio_stream_facts"
        || item.script_facts.completeness != ResourceManagerFactCompleteness::Complete
    {
        return Vec::new();
    }
    let facets = item
        .script_facts
        .facets
        .iter()
        .filter(|facet| matches!(facet, ResourceManagerTechnicalFacet::Audio { .. }))
        .collect::<Vec<_>>();
    if facets.is_empty() {
        Vec::new()
    } else {
        vec![json!({
            "audio_facet_count": facets.len(),
            "audio_facets": facets,
        })]
    }
}

fn software_values(
    field_id: &str,
    cardinality: ResourceIndexPipelineFieldCardinality,
    item: &ResourceManagerResourceItem,
) -> Vec<Value> {
    match field_id {
        "software.detected_formats" => detected_format_values(item, cardinality),
        "software.package_format" => detected_format_values(item, cardinality),
        "software.total_size_bytes" => vec![Value::from(item.script_facts.total_size_bytes)],
        "software.modified_at_unix_ms" => optional_u64(item.script_facts.modified_at_unix_ms),
        "software.detected_version"
            if item.script_facts.completeness == ResourceManagerFactCompleteness::Complete =>
        {
            one_string(item.script_facts.facets.iter().filter_map(|facet| {
                let ResourceManagerTechnicalFacet::Software { version, .. } = facet else {
                    return None;
                };
                version.clone()
            }))
        }
        "software.target_platforms"
            if item.script_facts.completeness == ResourceManagerFactCompleteness::Complete =>
        {
            many_strings(
                item.script_facts
                    .facets
                    .iter()
                    .flat_map(|facet| match facet {
                        ResourceManagerTechnicalFacet::Software { platforms, .. } => {
                            platforms.clone()
                        }
                        _ => Vec::new(),
                    }),
            )
        }
        "software.target_architectures"
            if item.script_facts.completeness == ResourceManagerFactCompleteness::Complete =>
        {
            many_strings(
                item.script_facts
                    .facets
                    .iter()
                    .flat_map(|facet| match facet {
                        ResourceManagerTechnicalFacet::Software { architectures, .. } => {
                            architectures.clone()
                        }
                        _ => Vec::new(),
                    }),
            )
        }
        "software.installer_kind"
            if item.script_facts.completeness == ResourceManagerFactCompleteness::Complete =>
        {
            one_string(item.script_facts.facets.iter().filter_map(|facet| {
                let ResourceManagerTechnicalFacet::Software { installer_kind, .. } = facet else {
                    return None;
                };
                installer_kind.clone()
            }))
        }
        _ => Vec::new(),
    }
}

fn visual_profile_values(operation: &str, item: &ResourceManagerResourceItem) -> Vec<Value> {
    let facets = item
        .script_facts
        .facets
        .iter()
        .filter(|facet| match operation {
            "resource.index.probe_image_local_facts" => {
                matches!(facet, ResourceManagerTechnicalFacet::Image { .. })
            }
            "resource.index.probe_video_local_facts" => {
                matches!(facet, ResourceManagerTechnicalFacet::Video { .. })
            }
            _ => false,
        })
        .collect::<Vec<_>>();
    vec![json!({
        "total_size_bytes": item.script_facts.total_size_bytes,
        "modified_at_unix_ms": item.script_facts.modified_at_unix_ms,
        "inspected_at_unix_ms": item.script_facts.inspected_at_unix_ms,
        "detected_formats": item.script_facts.detected_formats,
        "technical_facets": facets,
        "completeness": item.script_facts.completeness,
    })]
}

fn detected_format_values(
    item: &ResourceManagerResourceItem,
    cardinality: ResourceIndexPipelineFieldCardinality,
) -> Vec<Value> {
    match cardinality {
        ResourceIndexPipelineFieldCardinality::Single
            if item.script_facts.detected_formats.len() == 1 =>
        {
            vec![Value::String(item.script_facts.detected_formats[0].clone())]
        }
        ResourceIndexPipelineFieldCardinality::Single => Vec::new(),
        ResourceIndexPipelineFieldCardinality::Multiple => item
            .script_facts
            .detected_formats
            .iter()
            .cloned()
            .map(Value::String)
            .collect(),
    }
}

fn document_format_values(item: &ResourceManagerResourceItem) -> Vec<Value> {
    let facet_formats = item.script_facts.facets.iter().filter_map(|facet| {
        let ResourceManagerTechnicalFacet::Document { format, .. } = facet else {
            return None;
        };
        Some(format.clone())
    });
    let values = one_string(facet_formats);
    if values.is_empty() {
        detected_format_values(item, ResourceIndexPipelineFieldCardinality::Single)
    } else {
        values
    }
}

fn single_document_page_count(item: &ResourceManagerResourceItem) -> Vec<Value> {
    let facets = item
        .script_facts
        .facets
        .iter()
        .filter_map(|facet| {
            let ResourceManagerTechnicalFacet::Document { page_count, .. } = facet else {
                return None;
            };
            Some(page_count)
        })
        .collect::<Vec<_>>();
    if facets.len() == 1 {
        facets[0]
            .map(u64::from)
            .map(Value::from)
            .into_iter()
            .collect()
    } else {
        Vec::new()
    }
}

fn single_document_encryption(item: &ResourceManagerResourceItem) -> Vec<Value> {
    let facets = item
        .script_facts
        .facets
        .iter()
        .filter_map(|facet| {
            let ResourceManagerTechnicalFacet::Document { encrypted, .. } = facet else {
                return None;
            };
            Some(encrypted)
        })
        .collect::<Vec<_>>();
    if facets.len() == 1 {
        facets[0].map(Value::from).into_iter().collect()
    } else {
        Vec::new()
    }
}

fn optional_u64(value: Option<u64>) -> Vec<Value> {
    value.map(Value::from).into_iter().collect()
}

fn one_string(values: impl Iterator<Item = String>) -> Vec<Value> {
    let values = values
        .filter(|value| !value.trim().is_empty())
        .collect::<BTreeSet<_>>();
    if values.len() == 1 {
        values.into_iter().map(Value::String).collect()
    } else {
        Vec::new()
    }
}

fn many_strings(values: impl Iterator<Item = String>) -> Vec<Value> {
    values
        .filter(|value| !value.trim().is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(Value::String)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{ResourceManagerItemLlmSemantics, ResourceManagerItemScriptFacts};

    use crate::pipeline::resource_index_pipeline_catalog;
    use crate::pipeline_field_io::validate_json_object_value;

    #[test]
    fn static_software_boundary_reports_execution_mode_not_a_safety_verdict() {
        let catalog = resource_index_pipeline_catalog();
        let step = catalog
            .compiled_plans
            .iter()
            .flat_map(|plan| &plan.steps)
            .find(|step| step.operation == "resource.index.enforce_static_software_boundary")
            .expect("static software policy");
        let compiled = step
            .fields
            .iter()
            .find(|field| field.field.field_id == "software.static_inspection_status")
            .expect("static inspection status");
        let item = ResourceManagerResourceItem {
            item_id: "software-001".to_owned(),
            source_labels: vec!["software-001.bin".to_owned()],
            boundary_kind: Some(yichen_contracts::ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: Vec::new(),
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: Some(1),
                inspected_at_unix_ms: 1,
                detected_formats: vec!["exe".to_owned()],
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Partial,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        };

        let projected = project_local_pipeline_field_value(step, compiled, &item);
        assert_eq!(projected.status, ResourceIndexFieldValueStatus::Known);
        assert_eq!(
            projected.values,
            [Value::String("static_read_only".to_owned())]
        );
    }

    #[test]
    fn normalized_audio_script_output_satisfies_its_declared_object_shape() {
        let catalog = resource_index_pipeline_catalog();
        let step = catalog
            .compiled_plans
            .iter()
            .flat_map(|plan| &plan.steps)
            .find(|step| {
                step.operation == "resource.index.normalize_embedded_music_metadata"
                    && !step.fields.is_empty()
            })
            .expect("audio normalization step");
        let compiled = step
            .fields
            .iter()
            .find(|field| field.field.field_id == "music.audio_stream_facts")
            .expect("audio stream object field");
        let item = ResourceManagerResourceItem {
            item_id: "track-001".to_owned(),
            source_labels: vec!["track-001.flac".to_owned()],
            boundary_kind: Some(yichen_contracts::ResourceBoundaryKind::SingleFile),
            containing_group: None,
            indexing_note: String::new(),
            source_refs: Vec::new(),
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1_024,
                modified_at_unix_ms: Some(1),
                inspected_at_unix_ms: 1,
                detected_formats: vec!["flac".to_owned()],
                facets: vec![ResourceManagerTechnicalFacet::Audio {
                    duration_ms: Some(1_000),
                    container: Some("flac".to_owned()),
                    codec: Some("flac".to_owned()),
                    sample_rate_hz: Some(44_100),
                    bit_depth: Some(16),
                    channels: Some(2),
                    bitrate_bps: None,
                    lossless: Some(true),
                }],
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        };

        let projected = project_local_pipeline_field_value(step, compiled, &item);
        assert_eq!(projected.status, ResourceIndexFieldValueStatus::Known);
        assert_eq!(projected.values[0]["audio_facet_count"], 1);
        let mut paths = Vec::new();
        validate_json_object_value(
            &projected.values[0],
            compiled
                .field
                .json_object_contract
                .as_ref()
                .expect("declared object shape"),
            "values[0]",
            &mut paths,
        );
        assert!(paths.is_empty(), "script output shape errors: {paths:?}");

        let mut partial = item;
        partial.script_facts.completeness = ResourceManagerFactCompleteness::Partial;
        let partial_projection = project_local_pipeline_field_value(step, compiled, &partial);
        assert_eq!(
            partial_projection.status,
            ResourceIndexFieldValueStatus::Unknown,
            "a bounded prefix must not be published as complete audio metadata"
        );
        assert!(partial_projection.values.is_empty());
    }
}
