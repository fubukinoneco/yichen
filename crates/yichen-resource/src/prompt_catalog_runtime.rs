//! Deterministic compilation of the persisted prompt catalog into the exact
//! Workbench chat request used by resource indexing.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxSubmitRequest, RESOURCE_INDEX_PROMPT_ATTEMPTS, ResourceIndexClassificationDefinition,
    ResourceIndexPromptAttemptPreview, ResourceIndexPromptCatalog,
    ResourceIndexPromptPreviewMessage, ResourceIndexPromptPreviewStatus, ResourceIndexPromptStage,
    ResourceIndexPromptStagePreview, ResourceIndexPromptTemplate,
    ResourceIndexPromptTemplatePreview, ResourceIndexPromptThinkingMode,
};

const TASK_RULE_HEADING: &str = "TASK_RULE";
const FIELD_EXPLANATION_HEADING: &str = "FIELD_EXPLANATION";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceIndexPromptDynamicPayload {
    pub task_identity: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_definition: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field_prerequisites: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_instruction: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_mechanical_context: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_mechanical_context: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_reference_context: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_evidence_hits: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_options: Option<Value>,
    pub untrusted_source_data: Value,
    pub response_contract: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResourceIndexCompiledPrompt {
    pub prompt_id: String,
    pub prompt_version: u64,
    pub template_sha256: String,
    pub request_sha256: String,
    pub timeout_ms: u64,
    pub thinking_mode: ResourceIndexPromptThinkingMode,
    pub system_prompt: String,
    pub user_payload: Value,
    pub parameters: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIndexPromptCompileError {
    InvalidCatalog,
    UnknownPrompt,
    InvalidAttempt,
    InvalidExistingRequest,
    InvalidCompiledRequest,
    EncodingFailed,
}

pub fn compile_resource_index_prompt(
    catalog: &ResourceIndexPromptCatalog,
    prompt_id: &str,
    payload: ResourceIndexPromptDynamicPayload,
    attempt_index: usize,
) -> Result<ResourceIndexCompiledPrompt, ResourceIndexPromptCompileError> {
    catalog
        .validate()
        .map_err(|_| ResourceIndexPromptCompileError::InvalidCatalog)?;
    let template = catalog
        .template(prompt_id)
        .ok_or(ResourceIndexPromptCompileError::UnknownPrompt)?;
    if attempt_index >= RESOURCE_INDEX_PROMPT_ATTEMPTS {
        return Err(ResourceIndexPromptCompileError::InvalidAttempt);
    }
    validate_payload_shape(template, &payload)?;
    let system_prompt = render_system_prompt(template);
    let user_payload = serde_json::to_value(payload)
        .map_err(|_| ResourceIndexPromptCompileError::EncodingFailed)?;
    let parameters = prompt_parameters(template, attempt_index);
    let timeout_ms = template.parameters.timeout_ms_by_attempt[attempt_index];
    let request_sha256 = request_sha256(&system_prompt, &user_payload, &parameters, timeout_ms)?;
    Ok(ResourceIndexCompiledPrompt {
        prompt_id: template.prompt_id.clone(),
        prompt_version: template.version,
        template_sha256: template.content_sha256.clone(),
        request_sha256,
        timeout_ms,
        thinking_mode: ResourceIndexPromptThinkingMode::Disabled,
        system_prompt,
        user_payload,
        parameters,
    })
}

pub fn apply_resource_index_prompt_to_request(
    request: &mut LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
    prompt_id: &str,
    payload: ResourceIndexPromptDynamicPayload,
    attempt_index: usize,
) -> Result<ResourceIndexCompiledPrompt, ResourceIndexPromptCompileError> {
    let compiled = compile_resource_index_prompt(catalog, prompt_id, payload, attempt_index)?;
    request.input = json!({"messages": compiled_prompt_messages(&compiled)});
    request.parameters = compiled.parameters.clone();
    request
        .validate()
        .map_err(|_| ResourceIndexPromptCompileError::InvalidCompiledRequest)?;
    Ok(compiled)
}

/// Builds the settings preview with the same compiler and message serializer
/// used by production requests. Only resource-owned runtime values are
/// replaced with explicit markers; the current classification catalog remains
/// concrete so the user can inspect its actual insertion point and content.
pub fn preview_resource_index_prompt_stages(
    catalog: &ResourceIndexPromptCatalog,
    classification_options: &[ResourceIndexClassificationDefinition],
) -> Result<Vec<ResourceIndexPromptStagePreview>, ResourceIndexPromptCompileError> {
    catalog
        .validate()
        .map_err(|_| ResourceIndexPromptCompileError::InvalidCatalog)?;
    let mut stages = Vec::with_capacity(3);
    for stage in [
        ResourceIndexPromptStage::Fact,
        ResourceIndexPromptStage::Information,
        ResourceIndexPromptStage::Knowledge,
    ] {
        let mut templates = Vec::new();
        for template in catalog
            .templates
            .iter()
            .filter(|template| template.stage == stage)
        {
            templates.push(preview_resource_index_prompt_template(
                catalog,
                template,
                classification_options,
            )?);
        }
        let enabled = !templates.is_empty();
        stages.push(ResourceIndexPromptStagePreview {
            stage,
            status: if enabled {
                ResourceIndexPromptPreviewStatus::Enabled
            } else {
                ResourceIndexPromptPreviewStatus::NotEnabled
            },
            status_detail: if enabled {
                "当前阶段已启用；预览由生产提示词组装器生成，资源项运行值以明确占位符显示。"
                    .to_owned()
            } else {
                "本阶段尚未启用；当前没有可由生产组装器编译的提示词模板。".to_owned()
            },
            templates,
        });
    }
    Ok(stages)
}

fn preview_resource_index_prompt_template(
    catalog: &ResourceIndexPromptCatalog,
    template: &ResourceIndexPromptTemplate,
    classification_options: &[ResourceIndexClassificationDefinition],
) -> Result<ResourceIndexPromptTemplatePreview, ResourceIndexPromptCompileError> {
    let payload = preview_dynamic_payload(template, classification_options)?;
    let mut compiled_attempts = Vec::with_capacity(RESOURCE_INDEX_PROMPT_ATTEMPTS);
    for attempt_index in 0..RESOURCE_INDEX_PROMPT_ATTEMPTS {
        compiled_attempts.push(compile_resource_index_prompt(
            catalog,
            &template.prompt_id,
            payload.clone(),
            attempt_index,
        )?);
    }
    let first = compiled_attempts
        .first()
        .ok_or(ResourceIndexPromptCompileError::InvalidAttempt)?;
    let inserted_classifications = if template
        .dynamic_placeholders
        .iter()
        .any(|placeholder| placeholder == "classification_options")
    {
        classification_options.to_vec()
    } else {
        Vec::new()
    };
    Ok(ResourceIndexPromptTemplatePreview {
        prompt_id: template.prompt_id.clone(),
        prompt_version: template.version,
        display_name: template.display_name.clone(),
        task_template: template.task_template.clone(),
        protocol_block: template.protocol_block.clone(),
        field_explanation: template.field_explanation.clone(),
        response_schema: template.response_schema.clone(),
        dynamic_placeholders: template.dynamic_placeholders.clone(),
        messages: compiled_prompt_messages(first),
        classification_options: inserted_classifications,
        attempts: compiled_attempts
            .into_iter()
            .enumerate()
            .map(
                |(attempt_index, compiled)| ResourceIndexPromptAttemptPreview {
                    attempt_number: u8::try_from(attempt_index + 1)
                        .expect("prompt attempt count is bounded"),
                    parameters: compiled.parameters,
                    timeout_ms: compiled.timeout_ms,
                },
            )
            .collect(),
    })
}

fn preview_dynamic_payload(
    template: &ResourceIndexPromptTemplate,
    classification_options: &[ResourceIndexClassificationDefinition],
) -> Result<ResourceIndexPromptDynamicPayload, ResourceIndexPromptCompileError> {
    let allows = |key: &str| {
        template
            .dynamic_placeholders
            .iter()
            .any(|placeholder| placeholder == key)
    };
    let marker = |key: &str| json!({"$dynamic_resource_value": key});
    let classification_options = if allows("classification_options") {
        Some(
            serde_json::to_value(classification_options)
                .map_err(|_| ResourceIndexPromptCompileError::EncodingFailed)?,
        )
    } else {
        None
    };
    Ok(ResourceIndexPromptDynamicPayload {
        task_identity: marker("task_identity"),
        field_definition: allows("field_definition").then(|| marker("field_definition")),
        field_prerequisites: allows("field_prerequisites").then(|| marker("field_prerequisites")),
        item_instruction: allows("item_instruction").then(|| marker("item_instruction")),
        package_mechanical_context: allows("package_mechanical_context")
            .then(|| marker("package_mechanical_context")),
        item_mechanical_context: allows("item_mechanical_context")
            .then(|| marker("item_mechanical_context")),
        package_reference_context: allows("package_reference_context")
            .then(|| marker("package_reference_context")),
        item_evidence_hits: allows("item_evidence_hits").then(|| marker("item_evidence_hits")),
        classification_options,
        untrusted_source_data: marker("untrusted_source_data"),
        response_contract: json!({
            "$dynamic_resource_value": "response_contract",
            "protected_response_schema": &template.response_schema,
        }),
    })
}

fn compiled_prompt_messages(
    compiled: &ResourceIndexCompiledPrompt,
) -> Vec<ResourceIndexPromptPreviewMessage> {
    vec![
        ResourceIndexPromptPreviewMessage {
            role: "system".to_owned(),
            content: compiled.system_prompt.clone(),
        },
        ResourceIndexPromptPreviewMessage {
            role: "user".to_owned(),
            content: compiled.user_payload.to_string(),
        },
    ]
}

/// Transitional adapter for the existing strict fact builders. It does not
/// preserve their hard-coded system prompt. Instead it projects their typed
/// user object into the catalog's ordered dynamic payload and replaces the
/// complete chat body.
pub fn apply_resource_index_prompt_to_existing_request(
    request: &mut LlmToolboxSubmitRequest,
    catalog: &ResourceIndexPromptCatalog,
    prompt_id: &str,
    attempt_index: usize,
) -> Result<ResourceIndexCompiledPrompt, ResourceIndexPromptCompileError> {
    let payload = prompt_payload_from_existing_request(request)?;
    let payload = project_payload_for_template(catalog, prompt_id, payload)?;
    apply_resource_index_prompt_to_request(request, catalog, prompt_id, payload, attempt_index)
}

pub fn prompt_payload_from_existing_request(
    request: &LlmToolboxSubmitRequest,
) -> Result<ResourceIndexPromptDynamicPayload, ResourceIndexPromptCompileError> {
    let messages = request
        .input
        .get("messages")
        .and_then(Value::as_array)
        .ok_or(ResourceIndexPromptCompileError::InvalidExistingRequest)?;
    let user_content = messages
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .ok_or(ResourceIndexPromptCompileError::InvalidExistingRequest)?;
    let original = serde_json::from_str::<Value>(user_content)
        .map_err(|_| ResourceIndexPromptCompileError::InvalidExistingRequest)?;
    if original.get("task_identity").is_some() {
        return serde_json::from_value::<ResourceIndexPromptDynamicPayload>(original)
            .map_err(|_| ResourceIndexPromptCompileError::InvalidExistingRequest);
    }
    let object = original
        .as_object()
        .ok_or(ResourceIndexPromptCompileError::InvalidExistingRequest)?;

    let task_identity = json!({
        "task": object.get("task").cloned().unwrap_or(Value::Null),
        "batch": object.get("batch").cloned().unwrap_or(Value::Null),
    });
    let field_definition =
        optional_object(&[("field_contract_units", object.get("field_contract_units"))]);
    let field_prerequisites = optional_object(&[
        (
            "verified_facts",
            object
                .get("verified_prerequisites")
                .or_else(|| object.get("verified_facts")),
        ),
        (
            "required_field_ids",
            object.get("required_prerequisite_field_ids"),
        ),
    ]);
    if object
        .get("mechanical_input")
        .and_then(|input| input.get("items"))
        .and_then(Value::as_array)
        .is_some_and(|items| items.len() > 1)
    {
        return Err(ResourceIndexPromptCompileError::InvalidExistingRequest);
    }
    let (package_mechanical_context, item_mechanical_context, mechanical_item_instruction) =
        split_mechanical_input(object.get("mechanical_input"));
    let item_instruction = object
        .get("item_instruction")
        .cloned()
        .or(mechanical_item_instruction);
    let package_reference_context = object
        .get("package_reference_context")
        .or_else(|| {
            object
                .get("mechanical_input")
                .and_then(|input| input.get("package_reference_context"))
        })
        .cloned();
    let item_evidence_hits = object.get("evidence_bundle").cloned();
    let classification_options = object.get("classification_options").cloned();
    let response_contract = object
        .get("response_contract")
        .cloned()
        .ok_or(ResourceIndexPromptCompileError::InvalidExistingRequest)?;

    let consumed = [
        "task",
        "batch",
        "field_contract_units",
        "verified_prerequisites",
        "verified_facts",
        "required_prerequisite_field_ids",
        "item_instruction",
        "mechanical_input",
        "package_reference_context",
        "evidence_bundle",
        "classification_options",
        "response_contract",
    ];
    let untrusted_source_data = Value::Object(
        object
            .iter()
            .filter(|(key, _)| !consumed.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );

    Ok(ResourceIndexPromptDynamicPayload {
        task_identity,
        field_definition,
        field_prerequisites,
        item_instruction,
        package_mechanical_context,
        item_mechanical_context,
        package_reference_context,
        item_evidence_hits,
        classification_options,
        untrusted_source_data,
        response_contract,
    })
}

fn render_system_prompt(template: &ResourceIndexPromptTemplate) -> String {
    let mut prompt = format!(
        "{}\n\n{}\n{}",
        template.protocol_block, TASK_RULE_HEADING, template.task_template
    );
    if let Some(explanation) = &template.field_explanation {
        prompt.push_str("\n\n");
        prompt.push_str(FIELD_EXPLANATION_HEADING);
        prompt.push('\n');
        prompt.push_str(&template.display_name);
        prompt.push('\n');
        prompt.push_str(explanation);
    }
    prompt
}

fn prompt_parameters(template: &ResourceIndexPromptTemplate, attempt_index: usize) -> Value {
    // Resource indexing owns this per-request execution choice. It must not
    // mutate or depend on the Workbench channel's global thinking default.
    json!({
        "max_tokens": template.parameters.max_output_tokens_by_attempt[attempt_index],
        "temperature": f64::from(template.parameters.temperature_millis) / 1_000.0,
        "response_format": "json_object",
        "features": {
            "thinking": false,
        },
    })
}

fn request_sha256(
    system_prompt: &str,
    user_payload: &Value,
    parameters: &Value,
    timeout_ms: u64,
) -> Result<String, ResourceIndexPromptCompileError> {
    let bytes = serde_json::to_vec(&json!({
        "system_prompt": system_prompt,
        "user_payload": user_payload,
        "parameters": parameters,
        "execution_timeout_ms": timeout_ms,
    }))
    .map_err(|_| ResourceIndexPromptCompileError::EncodingFailed)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn validate_payload_shape(
    template: &ResourceIndexPromptTemplate,
    payload: &ResourceIndexPromptDynamicPayload,
) -> Result<(), ResourceIndexPromptCompileError> {
    let value = serde_json::to_value(payload)
        .map_err(|_| ResourceIndexPromptCompileError::EncodingFailed)?;
    let object = value
        .as_object()
        .ok_or(ResourceIndexPromptCompileError::EncodingFailed)?;
    if !payload.task_identity.is_object()
        || !payload.untrusted_source_data.is_object()
        || !payload.response_contract.is_object()
        || object.keys().any(|key| {
            !template
                .dynamic_placeholders
                .iter()
                .any(|allowed| allowed == key)
        })
        || template.dynamic_placeholders.iter().any(|required| {
            matches!(
                required.as_str(),
                "task_identity" | "untrusted_source_data" | "response_contract"
            ) && !object.contains_key(required)
        })
    {
        return Err(ResourceIndexPromptCompileError::InvalidExistingRequest);
    }
    Ok(())
}

fn optional_object(entries: &[(&str, Option<&Value>)]) -> Option<Value> {
    let object = entries
        .iter()
        .filter_map(|(key, value)| value.map(|value| ((*key).to_owned(), value.clone())))
        .collect::<Map<_, _>>();
    (!object.is_empty()).then_some(Value::Object(object))
}

fn project_payload_for_template(
    catalog: &ResourceIndexPromptCatalog,
    prompt_id: &str,
    mut payload: ResourceIndexPromptDynamicPayload,
) -> Result<ResourceIndexPromptDynamicPayload, ResourceIndexPromptCompileError> {
    let template = catalog
        .template(prompt_id)
        .ok_or(ResourceIndexPromptCompileError::UnknownPrompt)?;
    let allows = |key: &str| {
        template
            .dynamic_placeholders
            .iter()
            .any(|candidate| candidate == key)
    };
    if !allows("field_definition") {
        payload.field_definition = None;
    }
    if !allows("field_prerequisites") {
        payload.field_prerequisites = None;
    }
    if !allows("item_instruction") {
        payload.item_instruction = None;
    }
    if !allows("package_mechanical_context") {
        payload.package_mechanical_context = None;
    }
    if !allows("item_mechanical_context") {
        payload.item_mechanical_context = None;
    }
    if !allows("package_reference_context") {
        payload.package_reference_context = None;
    }
    if !allows("item_evidence_hits") {
        payload.item_evidence_hits = None;
    }
    if !allows("classification_options") {
        payload.classification_options = None;
    }
    Ok(payload)
}

fn split_mechanical_input(value: Option<&Value>) -> (Option<Value>, Option<Value>, Option<Value>) {
    let Some(object) = value.and_then(Value::as_object) else {
        return (None, None, None);
    };
    let package = object
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "items" | "package_reference_context"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<_, _>>();
    let mut item_instruction = None;
    let items = object.get("items").and_then(Value::as_array).map(|items| {
        items
            .iter()
            .map(|item| {
                let mut item = item.clone();
                if let Some(object) = item.as_object_mut() {
                    if item_instruction.is_none() {
                        item_instruction = object.remove("item_instruction").filter(|value| {
                            value
                                .as_str()
                                .is_some_and(|instruction| !instruction.is_empty())
                        });
                    } else {
                        object.remove("item_instruction");
                    }
                }
                item
            })
            .collect::<Vec<_>>()
    });
    (
        (!package.is_empty()).then_some(Value::Object(package)),
        items.map(|items| json!({"items": items})),
        item_instruction,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        LlmToolboxOperation, ResourceIndexPromptPreviewStatus, ResourceIndexPromptTemplateEdit,
        apply_resource_index_prompt_edits, default_resource_index_classification_definitions,
        default_resource_index_prompt_catalog,
    };

    fn existing_request() -> LlmToolboxSubmitRequest {
        LlmToolboxSubmitRequest {
            job_id: "resource-index-run-test".to_owned(),
            step_id: "attempt-1-fact-item-a-languages".to_owned(),
            channel_id: None,
            model_id: None,
            definition_fingerprint: None,
            operation: LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: json!({
                "messages": [
                    {"role": "system", "content": "legacy prompt must disappear"},
                    {"role": "user", "content": json!({
                        "task": "fill_stage1_fact_values_batch",
                        "batch": {"item_id": "item-a", "field_ids": ["languages"]},
                        "field_contract_units": [{"field_id": "languages"}],
                        "verified_prerequisites": {"official_original_names": ["DARK SOULS"]},
                        "mechanical_input": {
                            "package_name": "黑暗之魂",
                            "package_script_facts": {"boundary_kind": "directory"},
                            "items": [{"item_id": "item-a", "source_labels": ["DARK SOULS.zip"]}]
                        },
                        "evidence_bundle": {"hits": [{"hit_id": "hit-1"}]},
                        "response_contract": {"status": ["known", "unknown"]}
                    }).to_string()}
                ]
            }),
            parameters: json!({"max_tokens": 8192, "temperature": 1}),
        }
    }

    #[test]
    fn existing_fact_request_is_replaced_by_the_authoritative_catalog() {
        let catalog = default_resource_index_prompt_catalog();
        let mut request = existing_request();
        let compiled = apply_resource_index_prompt_to_existing_request(
            &mut request,
            &catalog,
            "fact.languages",
            0,
        )
        .expect("compiled request");
        let messages = request.input["messages"].as_array().expect("messages");
        let system = messages[0]["content"].as_str().expect("system");
        let user = messages[1]["content"].as_str().expect("user");
        assert!(system.contains("Complete only the one"));
        assert!(system.contains("内容语言"));
        assert!(
            system.contains(
                "PACKAGE_REFERENCE_CONTEXT contains completed sibling-item identity fields only for disambiguation"
            )
        );
        assert!(system.contains("Never copy a sibling fact into the current item"));
        assert!(!system.contains("legacy prompt"));
        assert!(user.contains("\"task_identity\""));
        assert!(user.contains("\"item_evidence_hits\""));
        assert_eq!(request.parameters["max_tokens"], 512);
        assert_eq!(
            request.parameters.pointer("/features/thinking"),
            Some(&Value::Bool(false))
        );
        assert!(request.parameters.get("provider_options").is_none());
        assert_eq!(
            compiled.thinking_mode,
            ResourceIndexPromptThinkingMode::Disabled
        );
        assert_eq!(compiled.template_sha256.len(), 64);
        assert_eq!(compiled.request_sha256.len(), 64);
    }

    #[test]
    fn resource_request_thinking_override_cannot_mutate_workbench_defaults() {
        let catalog = default_resource_index_prompt_catalog();
        let original = catalog.template("fact.languages").expect("language prompt");
        let mut parameters = original.parameters.clone();
        parameters.thinking_mode = ResourceIndexPromptThinkingMode::Enabled;
        let edited = apply_resource_index_prompt_edits(
            &catalog,
            &[ResourceIndexPromptTemplateEdit {
                prompt_id: original.prompt_id.clone(),
                expected_version: original.version,
                task_template: original.task_template.clone(),
                parameters,
            }],
            catalog.revision + 1,
        )
        .expect("historical editable setting remains loadable");
        let payload =
            prompt_payload_from_existing_request(&existing_request()).expect("prompt payload");
        let compiled =
            compile_resource_index_prompt(&edited, "fact.languages", payload, 0).expect("compile");

        assert_eq!(
            compiled.parameters.pointer("/features/thinking"),
            Some(&Value::Bool(false))
        );
        assert!(compiled.parameters.get("provider_options").is_none());
        assert_eq!(
            compiled.thinking_mode,
            ResourceIndexPromptThinkingMode::Disabled
        );
        assert_eq!(
            edited
                .template("fact.languages")
                .expect("edited prompt")
                .parameters
                .thinking_mode,
            ResourceIndexPromptThinkingMode::Enabled,
            "the resource request compiler must not rewrite persisted Workbench-facing defaults"
        );
    }

    #[test]
    fn settings_preview_uses_production_compiler_and_concrete_classifications() {
        let catalog = default_resource_index_prompt_catalog();
        let classifications = default_resource_index_classification_definitions();
        let previews =
            preview_resource_index_prompt_stages(&catalog, &classifications).expect("preview");
        assert_eq!(previews.len(), 3);
        assert_eq!(previews[0].stage, ResourceIndexPromptStage::Fact);
        assert_eq!(
            previews[0].status,
            ResourceIndexPromptPreviewStatus::Enabled
        );
        for disabled in &previews[1..] {
            assert_eq!(
                disabled.status,
                ResourceIndexPromptPreviewStatus::NotEnabled
            );
            assert!(disabled.templates.is_empty());
            assert!(disabled.status_detail.contains("尚未启用"));
        }

        let classification = previews[0]
            .templates
            .iter()
            .find(|preview| preview.prompt_id == "classification.item")
            .expect("classification preview");
        assert_eq!(
            classification
                .messages
                .iter()
                .map(|message| message.role.as_str())
                .collect::<Vec<_>>(),
            vec!["system", "user"]
        );
        assert!(
            classification.messages[0]
                .content
                .contains(&classification.task_template)
        );
        let user_payload =
            serde_json::from_str::<Value>(&classification.messages[1].content).expect("payload");
        assert_eq!(
            user_payload["task_identity"]["$dynamic_resource_value"],
            "task_identity"
        );
        assert_eq!(
            user_payload["response_contract"]["protected_response_schema"],
            classification.response_schema
        );
        assert_eq!(
            user_payload["classification_options"][0]["display_name"],
            classifications[0].display_name
        );
        assert_eq!(classification.classification_options, classifications);
        assert_eq!(
            classification.attempts.len(),
            RESOURCE_INDEX_PROMPT_ATTEMPTS
        );
        assert_eq!(classification.attempts[0].attempt_number, 1);
        assert_eq!(classification.attempts[2].attempt_number, 3);
        assert!(
            classification.attempts[0].parameters["max_tokens"].as_u64()
                < classification.attempts[2].parameters["max_tokens"].as_u64()
        );
    }

    #[test]
    fn settings_preview_reflects_the_saved_task_template() {
        let catalog = default_resource_index_prompt_catalog();
        let current = catalog.template("fact.languages").expect("template");
        let next = apply_resource_index_prompt_edits(
            &catalog,
            &[ResourceIndexPromptTemplateEdit {
                prompt_id: current.prompt_id.clone(),
                expected_version: current.version,
                task_template: "TASK: Use the saved authoritative preview text.".to_owned(),
                parameters: current.parameters.clone(),
            }],
            catalog.revision + 1,
        )
        .expect("edit");
        let previews = preview_resource_index_prompt_stages(
            &next,
            &default_resource_index_classification_definitions(),
        )
        .expect("preview");
        let languages = previews[0]
            .templates
            .iter()
            .find(|preview| preview.prompt_id == "fact.languages")
            .expect("language preview");
        assert_eq!(
            languages.task_template,
            "TASK: Use the saved authoritative preview text."
        );
        assert!(
            languages.messages[0]
                .content
                .contains("TASK: Use the saved authoritative preview text.")
        );
    }

    #[test]
    fn compiled_identity_prompts_preserve_multi_value_semantics() {
        let catalog = default_resource_index_prompt_catalog();
        let payload = prompt_payload_from_existing_request(&existing_request()).expect("payload");
        let origins =
            compile_resource_index_prompt(&catalog, "fact.origin_regions", payload.clone(), 0)
                .expect("origin prompt");
        assert!(origins.system_prompt.contains("允许多个来源地"));
        assert!(
            origins
                .system_prompt
                .contains("extracting every distinct supported value")
        );
        let names =
            compile_resource_index_prompt(&catalog, "fact.translated_names", payload.clone(), 0)
                .expect("translated-name prompt");
        assert!(
            names
                .system_prompt
                .contains("extracting every distinct supported value")
        );
    }

    #[test]
    fn retry_attempts_expand_tokens_and_timeout_without_changing_template_digest() {
        let catalog = default_resource_index_prompt_catalog();
        let payload = prompt_payload_from_existing_request(&existing_request()).expect("payload");
        let first = compile_resource_index_prompt(&catalog, "fact.languages", payload.clone(), 0)
            .expect("first");
        let third =
            compile_resource_index_prompt(&catalog, "fact.languages", payload, 2).expect("third");
        assert_eq!(first.template_sha256, third.template_sha256);
        assert!(first.parameters["max_tokens"].as_u64() < third.parameters["max_tokens"].as_u64());
        assert!(first.timeout_ms < third.timeout_ms);
        assert!(first.parameters.get("timeout_ms").is_none());
        assert!(third.parameters.get("timeout_ms").is_none());
        assert_ne!(first.request_sha256, third.request_sha256);
    }

    #[test]
    fn one_item_instruction_is_isolated_from_mechanical_context() {
        let catalog = default_resource_index_prompt_catalog();
        let mut request = existing_request();
        let user = request
            .input
            .pointer_mut("/messages/1/content")
            .and_then(|value| value.as_str())
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("legacy user payload");
        let mut user = user;
        user["mechanical_input"]["items"][0]["item_instruction"] =
            Value::String("Use the numbered volume label as an identity anchor.".to_owned());
        request.input["messages"][1]["content"] = Value::String(user.to_string());

        apply_resource_index_prompt_to_existing_request(
            &mut request,
            &catalog,
            "fact.languages",
            0,
        )
        .expect("compiled request");
        let payload = request
            .input
            .pointer("/messages/1/content")
            .and_then(Value::as_str)
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("compiled payload");
        assert_eq!(
            payload["item_instruction"],
            "Use the numbered volume label as an identity anchor."
        );
        assert!(
            payload
                .pointer("/item_mechanical_context/items/0/item_instruction")
                .is_none()
        );
    }

    #[test]
    fn classification_options_are_a_typed_prompt_section() {
        let catalog = default_resource_index_prompt_catalog();
        let mut request = existing_request();
        let user = request
            .input
            .pointer("/messages/1/content")
            .and_then(Value::as_str)
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("legacy user payload");
        let mut user = user;
        user["classification_options"] = json!([{
            "classification_id": "resource.game",
            "display_name": "Game",
            "explanation": "An interactive software work."
        }]);
        request.input["messages"][1]["content"] = Value::String(user.to_string());

        apply_resource_index_prompt_to_existing_request(
            &mut request,
            &catalog,
            "classification.item",
            0,
        )
        .expect("classification prompt");
        let messages = request.input["messages"].as_array().expect("messages");
        let system = messages[0]["content"].as_str().expect("system");
        let payload = messages[1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("compiled payload");
        assert!(system.contains("CLASSIFICATION_OPTIONS"));
        assert!(system.contains("高置信度模型知识可以使用空 evidence_urls"));
        assert_eq!(
            payload["classification_options"][0]["classification_id"],
            "resource.game"
        );
        assert!(
            payload["untrusted_source_data"]
                .get("classification_options")
                .is_none()
        );
    }

    #[test]
    fn sibling_summary_is_separated_from_current_item_mechanics() {
        let catalog = default_resource_index_prompt_catalog();
        let mut request = existing_request();
        let user = request
            .input
            .pointer("/messages/1/content")
            .and_then(Value::as_str)
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("legacy user payload");
        let mut user = user;
        user["mechanical_input"]["package_reference_context"] = json!([{
            "item_id": "item-previous",
            "fields": [{"field_id": "fact.official_original_names", "status": "known"}]
        }]);
        request.input["messages"][1]["content"] = Value::String(user.to_string());

        apply_resource_index_prompt_to_existing_request(
            &mut request,
            &catalog,
            "fact.languages",
            0,
        )
        .expect("compiled fact prompt");
        let payload = request.input["messages"][1]["content"]
            .as_str()
            .and_then(|content| serde_json::from_str::<Value>(content).ok())
            .expect("compiled payload");
        assert_eq!(
            payload["package_reference_context"][0]["item_id"],
            "item-previous"
        );
        assert!(
            payload
                .pointer("/package_mechanical_context/package_reference_context")
                .is_none()
        );
    }

    #[test]
    fn protected_payload_keys_fail_closed_for_the_wrong_template() {
        let catalog = default_resource_index_prompt_catalog();
        let payload = prompt_payload_from_existing_request(&existing_request()).expect("payload");
        assert_eq!(
            compile_resource_index_prompt(&catalog, "boundary.directory_decision", payload, 0),
            Err(ResourceIndexPromptCompileError::InvalidExistingRequest)
        );
    }
}
