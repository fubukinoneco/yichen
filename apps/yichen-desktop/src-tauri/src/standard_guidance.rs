use std::ffi::OsString;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Manager};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};

use crate::beichen::DesktopBeichenState;
use crate::vision_utility::{VisionUtilityError, run_bounded_process};

pub(crate) const STANDARD_GUIDANCE_COMMAND: &str = "standard.guidance.read";
const OUTPUT_MAX_BYTES: usize = 24 * 1024;
const ROOTS: [&str; 3] = [
    "beichen.sequence.authoring_guide",
    "beichen.hub.operating_guide",
    "yichen.framework.operating_guide",
];

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum StandardGuidanceRequest {
    Catalog,
    Read {
        guide_id: String,
        #[serde(default)]
        purpose: Option<String>,
    },
}

impl StandardGuidanceRequest {
    fn arguments(&self) -> Result<Vec<OsString>, &'static str> {
        let mut arguments = vec![OsString::from("--standard-guidance")];
        match self {
            Self::Catalog => arguments.push(OsString::from("catalog")),
            Self::Read { guide_id, purpose } => {
                if !valid_locator(guide_id) || purpose.as_ref().is_some_and(|v| !valid_purpose(v)) {
                    return Err("guidance.request_invalid");
                }
                arguments.extend([
                    OsString::from("read"),
                    OsString::from("--guide-id"),
                    OsString::from(guide_id),
                ]);
                if let Some(purpose) = purpose {
                    arguments.extend([OsString::from("--purpose"), OsString::from(purpose)]);
                }
            }
        }
        Ok(arguments)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GuidePurpose {
    purpose: String,
    title: String,
    node_ids: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GuideRoot {
    guide_id: String,
    guide_name: String,
    version: String,
    description: String,
    purposes: Vec<GuidePurpose>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GuideCatalog {
    contract: String,
    navigation_kind: String,
    roots: Vec<GuideRoot>,
    read_only: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GuideReading {
    guide_id: String,
    guide_name: String,
    version: String,
    definition_hash: String,
    requested_locator: String,
    locator_kind: String,
    requested_purpose: Option<String>,
    purpose: String,
    resolution: String,
    included_nodes: Vec<String>,
    content: String,
    complete: bool,
    read_only: bool,
}

fn valid_locator(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.as_bytes()[0].is_ascii_alphabetic()
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._:-/".contains(&byte))
}

fn valid_purpose(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn unique_nodes(nodes: &[String]) -> bool {
    !nodes.is_empty()
        && nodes.len() <= 64
        && nodes.iter().all(|node| valid_purpose(node))
        && nodes.iter().enumerate().all(|(index, node)| !nodes[..index].contains(node))
}

fn bounded_label(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn decode_output(request: &StandardGuidanceRequest, bytes: &[u8]) -> Result<Value, &'static str> {
    let output: Value = serde_json::from_slice(bytes).map_err(|_| "guidance.response_invalid")?;
    if serde_json::to_vec(&output).map_err(|_| "guidance.response_invalid")?.len() > OUTPUT_MAX_BYTES {
        return Err("guidance.output_too_large");
    }
    if let Some(code) = output.get("error").and_then(Value::as_str) {
        return Err(match code {
            "guidance_output_too_large" => "guidance.output_too_large",
            "guidance_locator_unknown" => "guidance.locator_unknown",
            "guidance_locator_invalid" | "guidance_purpose_invalid" | "guidance_request_invalid" => "guidance.request_invalid",
            "guidance_source_invalid" => "guidance.source_invalid",
            _ => "guidance.response_invalid",
        });
    }
    match request {
        StandardGuidanceRequest::Catalog => {
            let catalog: GuideCatalog = serde_json::from_value(output.clone()).map_err(|_| "guidance.response_invalid")?;
            if catalog.contract != "yichen.standard-guidance.catalog.v1"
                || catalog.navigation_kind != "guide_navigation"
                || !catalog.read_only
                || catalog.roots.len() != ROOTS.len()
                || catalog.roots.iter().zip(ROOTS).any(|(root, id)| root.guide_id != id)
            {
                return Err("guidance.response_invalid");
            }
            for root in catalog.roots {
                if !bounded_label(&root.guide_name, 256)
                    || !bounded_label(&root.version, 128)
                    || !bounded_label(&root.description, 2048)
                    || root.purposes.is_empty()
                    || root.purposes.len() > 64
                    || !root.purposes.iter().any(|purpose| purpose.purpose == "index")
                    || root.purposes.iter().enumerate().any(|(index, purpose)| {
                        !valid_purpose(&purpose.purpose)
                            || !bounded_label(&purpose.title, 512)
                            || !unique_nodes(&purpose.node_ids)
                            || root.purposes[..index].iter().any(|old| old.purpose == purpose.purpose)
                    })
                {
                    return Err("guidance.response_invalid");
                }
            }
        }
        StandardGuidanceRequest::Read { guide_id, purpose } => {
            let reading: GuideReading = serde_json::from_value(output.clone()).map_err(|_| "guidance.response_invalid")?;
            if !ROOTS.contains(&reading.guide_id.as_str())
                || reading.requested_locator != *guide_id
                || reading.requested_purpose != *purpose
                || !bounded_label(&reading.guide_name, 256)
                || !bounded_label(&reading.version, 128)
                || reading.definition_hash.len() != 64
                || !reading.definition_hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                || !matches!(reading.locator_kind.as_str(), "root" | "guide_ref" | "handbook_ref" | "recovery_ref" | "manual_ref")
                || !valid_purpose(&reading.purpose)
                || !matches!(reading.resolution.as_str(), "index" | "known_purpose" | "unknown_purpose_index")
                || !unique_nodes(&reading.included_nodes)
                || reading.content.trim().is_empty()
                || !reading.complete
                || !reading.read_only
                || (reading.resolution != "known_purpose" && reading.purpose != "index")
            {
                return Err("guidance.response_invalid");
            }
        }
    }
    Ok(output)
}

fn read_bundled(beichen: &DesktopBeichenState, request: &StandardGuidanceRequest) -> Result<Value, &'static str> {
    let arguments = request.arguments()?;
    let (executable, resource_root, data_root) = beichen.vision_utility_roots();
    if !executable.is_file() || !resource_root.is_dir() || !data_root.is_dir() {
        return Err("guidance.runtime_unavailable");
    }
    let output = run_bounded_process(
        executable,
        &data_root,
        "standard-guidance",
        arguments,
        Duration::from_secs(8),
        (OUTPUT_MAX_BYTES + 1) as u64,
        None,
    ).map_err(|error| match error {
        VisionUtilityError::TimedOut => "guidance.timed_out",
        VisionUtilityError::OutputTooLarge => "guidance.output_too_large",
        VisionUtilityError::RuntimeUnavailable | VisionUtilityError::PlatformUnsupported => "guidance.runtime_unavailable",
        _ => "guidance.read_failed",
    })?;
    let response = decode_output(request, &output.stdout)?;
    if !output.status.success() {
        return Err("guidance.read_failed");
    }
    Ok(response)
}

#[tauri::command]
pub(crate) async fn standard_guidance_read(
    app: AppHandle,
    request: CommandEnvelope<StandardGuidanceRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != STANDARD_GUIDANCE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request.payload.arguments()?;
    let trace = request.trace.child(crate::ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    let command_id = request.command_id;
    let response = tauri::async_runtime::spawn_blocking(move || {
        read_bundled(&app.state::<DesktopBeichenState>(), &request.payload)
    }).await.map_err(|_| "guidance.read_failed")??;
    CommandResponseEnvelope::succeeded(trace, command_id, response).map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn reading() -> Value {
        json!({"guide_id": ROOTS[2], "guide_name": "Framework guide", "version": "2.0.0",
            "definition_hash": "a".repeat(64), "requested_locator": ROOTS[2], "locator_kind": "root",
            "requested_purpose": "pixel_character", "purpose": "pixel_character", "resolution": "known_purpose",
            "included_nodes": ["pixel_common", "pixel_character", "pixel_room"],
            "content": "Complete block with the final paragraph.", "complete": true, "read_only": true})
    }

    #[test]
    fn requests_are_only_the_fixed_cold_reader_arguments() {
        let request = StandardGuidanceRequest::Read { guide_id: ROOTS[2].into(), purpose: Some("pixel_character".into()) };
        assert_eq!(request.arguments().unwrap(), ["--standard-guidance", "read", "--guide-id", ROOTS[2], "--purpose", "pixel_character"].map(OsString::from));
        for payload in [json!({"operation":"execute"}), json!({"operation":"read","guide_id":ROOTS[2],"path":"private"}), json!({"operation":"catalog","guide_id":ROOTS[2]})] {
            assert!(serde_json::from_value::<StandardGuidanceRequest>(payload).is_err());
        }
        for locator in ["../private", "C:\\private", "--stdio", "yichen.framework.operating_guide\n"] {
            assert!(StandardGuidanceRequest::Read { guide_id: locator.into(), purpose: None }.arguments().is_err());
        }
    }

    #[test]
    fn reading_requires_whole_bounded_source_matching_output() {
        let request = StandardGuidanceRequest::Read { guide_id: ROOTS[2].into(), purpose: Some("pixel_character".into()) };
        assert!(decode_output(&request, &serde_json::to_vec(&reading()).unwrap()).is_ok());
        for (key, value) in [("complete", json!(false)), ("read_only", json!(false)), ("requested_locator", json!(ROOTS[0])), ("requested_purpose", json!("other")), ("content", json!("")), ("included_nodes", json!(["pixel_common","pixel_common"])), ("receipt", json!("invented")), ("content", json!("\u{4e2d}".repeat(9000)))] {
            let mut invalid = reading();
            invalid[key] = value;
            assert!(decode_output(&request, &serde_json::to_vec(&invalid).unwrap()).is_err());
        }
        assert_eq!(decode_output(&request, br#"{"error":"guidance_output_too_large","message":"Choose a smaller purpose","details":{}}"#).unwrap_err(), "guidance.output_too_large");
    }
}
