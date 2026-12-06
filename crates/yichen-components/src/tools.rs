use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Value, json};
use yichen_contracts::{
    COMPONENT_CONTENT_CONTRACT_VERSION, COMPONENT_MAX_STATUS_BYTES,
    COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES, COMPONENT_STATUS_TOOL_WRAPPER_RESERVE_BYTES,
    ComponentConfirmationPolicy, ComponentContentToolDefinition, ComponentContentToolMode,
    ComponentContentToolRuntimeKind, ComponentServiceMode, ConfirmationRisk,
    YichenToolConfirmationPolicy, YichenToolDefinition, YichenToolExecutionLimits,
    YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage, YichenToolSideEffect,
    YichenToolWorkspaceScope,
};

const _: () = assert!(
    COMPONENT_MAX_STATUS_BYTES + COMPONENT_STATUS_TOOL_WRAPPER_RESERVE_BYTES
        <= COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES
);

use crate::authoring::{
    EmbeddedAuthorSchemas, embedded_author_manifests, embedded_author_schema_values,
};

pub const COMPONENT_INSTANCE_TOOLS_PACKAGE_ID: &str = "yichen.component_instances";
pub const COMPONENT_INSTANCE_LIST_TOOL_ID: &str = "yichen.component_instances.list";
pub const COMPONENT_INSTANCE_STATUS_TOOL_ID: &str = "yichen.component_instances.status";
pub const COMPONENT_CONTENT_RUNTIME_TOOLS_PACKAGE_ID: &str = "yichen.component_content";
pub const COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID: &str = "yichen.component_content.patch_status";
#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub const JOURNAL_CONTENT_TOOLS_PACKAGE_ID: &str = "yichen.journal.content";
#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub const JOURNAL_CONTENT_INSPECT_TOOL_ID: &str = "yichen.journal.content.inspect";
#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub const JOURNAL_CONTENT_PATCH_TOOL_ID: &str = "yichen.journal.content.patch";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ComponentContentToolRuntimeBinding {
    pub component_id: String,
    pub tool_id: String,
    pub runtime_kind: ComponentContentToolRuntimeKind,
}

#[must_use]
pub fn component_runtime_tool_package() -> YichenToolPackage {
    YichenToolPackage {
        package_id: COMPONENT_INSTANCE_TOOLS_PACKAGE_ID.to_owned(),
        version: "0.2.0".to_owned(),
        display_name: "Component instances".to_owned(),
        summary: "Read actor-scoped component instance lifecycle and safe status summaries."
            .to_owned(),
        manual_ref: "manual.component_instances".to_owned(),
        provider_module: "module.component_runtime".to_owned(),
        tools: vec![
            YichenToolDefinition {
                tool_id: COMPONENT_INSTANCE_LIST_TOOL_ID.to_owned(),
                package_id: COMPONENT_INSTANCE_TOOLS_PACKAGE_ID.to_owned(),
                version: "0.2.0".to_owned(),
                display_name: "List component instances".to_owned(),
                summary: "List visible instances with lifecycle and bounded status metadata."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "component_id": {"type": ["string", "null"], "minLength": 3, "maxLength": 128},
                        "include_suspended": {"type": "boolean"},
                        "cursor": {"type": ["string", "null"], "minLength": 1, "maxLength": 192},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 64, "default": 32}
                    }
                }),
                output_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["instances", "next_cursor"],
                    "properties": {
                        "instances": {
                            "type": "array",
                            "maxItems": 64,
                            "items": component_instance_list_item_schema()
                        },
                        "next_cursor": {"type": ["string", "null"], "minLength": 1, "maxLength": 192}
                    }
                }),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["component.instance.status.read".to_owned()],
                execution_limits: Some(read_limits()),
                manual_ref: "manual.component_instances_list".to_owned(),
                provider_module: "module.component_runtime".to_owned(),
            },
            YichenToolDefinition {
                tool_id: COMPONENT_INSTANCE_STATUS_TOOL_ID.to_owned(),
                package_id: COMPONENT_INSTANCE_TOOLS_PACKAGE_ID.to_owned(),
                version: "0.2.0".to_owned(),
                display_name: "Read component status".to_owned(),
                summary: "Read one instance's lifecycle and safe status cache without reading its content."
                    .to_owned(),
                input_schema: json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["instance_id"],
                    "properties": {"instance_id": {"type": "string", "minLength": 1, "maxLength": 192}}
                }),
                output_schema: normalized_author_status_schema(),
                execution_mode: YichenToolExecutionMode::Immediate,
                side_effect: YichenToolSideEffect::Read,
                risk: ConfirmationRisk::Routine,
                confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
                workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
                identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
                required_permissions: vec!["component.instance.status.read".to_owned()],
                execution_limits: Some(read_limits()),
                manual_ref: "manual.component_instances_status".to_owned(),
                provider_module: "module.component_runtime".to_owned(),
            },
        ],
    }
}

#[must_use]
pub fn component_content_runtime_tool_package() -> YichenToolPackage {
    YichenToolPackage {
        package_id: COMPONENT_CONTENT_RUNTIME_TOOLS_PACKAGE_ID.to_owned(),
        version: "0.2.0".to_owned(),
        display_name: "Component content runtime".to_owned(),
        summary: "Read the bounded lifecycle outcome of an admitted component content patch."
            .to_owned(),
        manual_ref: "manual.component_content_runtime".to_owned(),
        provider_module: "module.component_runtime".to_owned(),
        tools: vec![YichenToolDefinition {
            tool_id: COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID.to_owned(),
            package_id: COMPONENT_CONTENT_RUNTIME_TOOLS_PACKAGE_ID.to_owned(),
            version: "0.2.0".to_owned(),
            display_name: "Read component patch outcome".to_owned(),
            summary: "Read whether one actor-scoped content patch is queued, applied, or rejected."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["instance_id", "patch_id"],
                "properties": {
                    "instance_id": {"type": "string", "minLength": 1, "maxLength": 192},
                    "patch_id": {"type": "string", "minLength": 1, "maxLength": 192}
                }
            }),
            output_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "contract_version",
                    "component_id",
                    "instance_id",
                    "patch_id",
                    "status",
                    "expected_revision",
                    "resulting_revision",
                    "cause"
                ],
                "properties": {
                    "contract_version": {"type": "integer", "const": COMPONENT_CONTENT_CONTRACT_VERSION},
                    "component_id": {"type": "string", "minLength": 3, "maxLength": 192},
                    "instance_id": {"type": "string", "minLength": 1, "maxLength": 192},
                    "patch_id": {"type": "string", "minLength": 1, "maxLength": 192},
                    "status": {"type": "string", "enum": ["queued", "applied", "rejected"]},
                    "expected_revision": {"type": "integer", "minimum": 1},
                    "resulting_revision": {"type": ["integer", "null"], "minimum": 1},
                    "cause": {"type": ["string", "null"], "minLength": 3, "maxLength": 192}
                }
            }),
            execution_mode: YichenToolExecutionMode::Immediate,
            side_effect: YichenToolSideEffect::Read,
            risk: ConfirmationRisk::Routine,
            confirmation_policy: YichenToolConfirmationPolicy::NotRequired,
            workspace_scopes: vec![YichenToolWorkspaceScope::Personal],
            identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
            required_permissions: vec!["component.content.patch_status.read".to_owned()],
            execution_limits: Some(read_limits()),
            manual_ref: "manual.component_content_patch_status".to_owned(),
            provider_module: "module.component_runtime".to_owned(),
        }],
    }
}

pub fn component_content_tool_packages() -> Result<Vec<YichenToolPackage>, ComponentToolCatalogError>
{
    let manifests = embedded_author_manifests()
        .map_err(|_| ComponentToolCatalogError::EmbeddedAuthorSourcesInvalid)?;
    let schemas = embedded_author_schema_values()
        .map_err(|_| ComponentToolCatalogError::EmbeddedAuthorSourcesInvalid)?;
    content_tool_packages_from_sources(manifests, schemas)
}

pub fn content_tool_packages_from_sources(
    manifests: Vec<yichen_contracts::ComponentAuthorManifest>,
    schemas: EmbeddedAuthorSchemas,
) -> Result<Vec<YichenToolPackage>, ComponentToolCatalogError> {
    let mut packages = Vec::new();
    for manifest in manifests {
        if manifest.content.content_tools.is_empty() {
            continue;
        }
        let package_id = format!("{}.content", manifest.component_id);
        let provider_module = format!("component.{}", manifest.component_id.replace('.', "_"));
        let workspace_scopes = match manifest.instance_rules.service_mode {
            ComponentServiceMode::LocalOnly => vec![YichenToolWorkspaceScope::Personal],
            ComponentServiceMode::WorkspaceService => vec![
                YichenToolWorkspaceScope::Personal,
                YichenToolWorkspaceScope::Server,
            ],
        };
        let mut identity_kinds = vec![YichenToolIdentityKind::FormalDevice];
        if manifest.instance_rules.temporary_identity_allowed {
            identity_kinds.push(YichenToolIdentityKind::Temporary);
        }
        let build_context = ContentToolBuildContext {
            component_id: &manifest.component_id,
            package_id: &package_id,
            provider_module: &provider_module,
            manual_ref: &manifest.content.manual_ref,
            workspace_scopes: &workspace_scopes,
            identity_kinds: &identity_kinds,
            schemas: &schemas,
        };
        let mut tools = manifest
            .content
            .content_tools
            .iter()
            .map(|tool| build_content_tool(&build_context, tool))
            .collect::<Result<Vec<_>, _>>()?;
        tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        let package = YichenToolPackage {
            package_id,
            version: manifest.component_version,
            display_name: manifest.display_name,
            summary: manifest.summary,
            manual_ref: manifest.content.manual_ref,
            provider_module,
            tools,
        };
        package
            .validate()
            .map_err(|_| ComponentToolCatalogError::GeneratedPackageInvalid)?;
        packages.push(package);
    }
    packages.sort_by(|left, right| left.package_id.cmp(&right.package_id));
    Ok(packages)
}

pub fn component_content_tool_runtime_bindings()
-> Result<Vec<ComponentContentToolRuntimeBinding>, ComponentToolCatalogError> {
    runtime_bindings_from_manifests(
        &embedded_author_manifests()
            .map_err(|_| ComponentToolCatalogError::EmbeddedAuthorSourcesInvalid)?,
    )
}

#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub fn journal_content_tool_package() -> Result<YichenToolPackage, ComponentToolCatalogError> {
    content_tool_packages_from_sources(
        vec![crate::system_journal_author_manifest()],
        crate::test_fixtures::journal_schema_values(),
    )?
    .into_iter()
    .find(|package| package.package_id == JOURNAL_CONTENT_TOOLS_PACKAGE_ID)
    .ok_or(ComponentToolCatalogError::JournalPackageMissing)
}

pub fn component_tool_packages() -> Result<Vec<YichenToolPackage>, ComponentToolCatalogError> {
    let mut packages = vec![
        component_runtime_tool_package(),
        component_content_runtime_tool_package(),
    ];
    packages.extend(component_content_tool_packages()?);
    packages.sort_by(|left, right| left.package_id.cmp(&right.package_id));
    Ok(packages)
}

pub fn runtime_bindings_from_manifests(
    manifests: &[yichen_contracts::ComponentAuthorManifest],
) -> Result<Vec<ComponentContentToolRuntimeBinding>, ComponentToolCatalogError> {
    if manifests
        .iter()
        .any(|manifest| manifest.validate().is_err())
    {
        return Err(ComponentToolCatalogError::EmbeddedAuthorSourcesInvalid);
    }
    let mut bindings =
        manifests
            .iter()
            .flat_map(|manifest| {
                manifest.content.content_tools.iter().map(|tool| {
                    ComponentContentToolRuntimeBinding {
                        component_id: manifest.component_id.clone(),
                        tool_id: tool.tool_id.clone(),
                        runtime_kind: tool.runtime_kind,
                    }
                })
            })
            .collect::<Vec<_>>();
    bindings.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    if bindings
        .windows(2)
        .any(|pair| pair[0].tool_id == pair[1].tool_id)
    {
        return Err(ComponentToolCatalogError::RuntimeBindingDuplicate);
    }
    Ok(bindings)
}

fn read_limits() -> YichenToolExecutionLimits {
    YichenToolExecutionLimits {
        timeout_ms: 3_000,
        max_result_bytes: COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES,
        max_concurrency: 4,
    }
}

fn normalized_author_status_schema() -> Value {
    let mut projection_variants = vec![json!({"type": "null"})];
    if let (Ok(manifests), Ok(schemas)) =
        (embedded_author_manifests(), embedded_author_schema_values())
    {
        for manifest in manifests {
            let Some(mut schema) = schemas
                .get(&(
                    manifest.component_id,
                    manifest.instance_rules.status_summary.schema_ref,
                ))
                .cloned()
            else {
                continue;
            };
            close_status_projection_schema(&mut schema, None);
            projection_variants.push(schema);
        }
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version",
            "component_id",
            "instance_id",
            "instance_revision",
            "lifecycle_state",
            "status_revision",
            "projection"
        ],
        "properties": {
            "schema_version": {"type": "integer", "minimum": 1, "maximum": 65535},
            "component_id": {"type": "string", "minLength": 3, "maxLength": 128},
            "instance_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "instance_revision": {"type": "integer", "minimum": 1},
            "lifecycle_state": {
                "type": "string",
                "enum": ["active", "suspended", "pending_destroy", "destroyed"]
            },
            "status_revision": {"type": ["integer", "null"], "minimum": 1},
            "projection": {
                "maxProperties": yichen_contracts::COMPONENT_STATUS_MAX_PROJECTION_FIELDS,
                "anyOf": projection_variants
            }
        }
    })
}

fn component_instance_list_item_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "schema_version",
            "component_id",
            "instance_id",
            "instance_revision",
            "lifecycle_state",
            "status_revision"
        ],
        "properties": {
            "schema_version": {"type": "integer", "minimum": 1, "maximum": 65535},
            "component_id": {"type": "string", "minLength": 3, "maxLength": 128},
            "instance_id": {"type": "string", "minLength": 1, "maxLength": 192},
            "instance_revision": {"type": "integer", "minimum": 1},
            "lifecycle_state": {
                "type": "string",
                "enum": ["active", "suspended", "pending_destroy", "destroyed"]
            },
            "status_revision": {"type": ["integer", "null"], "minimum": 1}
        }
    })
}

fn close_status_projection_schema(schema: &mut Value, field_name: Option<&str>) {
    if matches!(
        field_name,
        Some("current_object_reference" | "selection_reference")
    ) && schema_allows_object(schema)
    {
        *schema = strict_instance_object_reference_schema();
        return;
    }
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if schema_type_allows_object(object.get("type")) {
        object.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    if let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) {
        for (name, child) in properties {
            close_status_projection_schema(child, Some(name));
        }
    }
    if let Some(items) = object.get_mut("items") {
        close_status_projection_schema(items, None);
    }
    for keyword in ["allOf", "anyOf", "oneOf"] {
        if let Some(variants) = object.get_mut(keyword).and_then(Value::as_array_mut) {
            for variant in variants {
                close_status_projection_schema(variant, None);
            }
        }
    }
}

fn schema_allows_object(schema: &Value) -> bool {
    schema
        .as_object()
        .is_some_and(|object| schema_type_allows_object(object.get("type")))
}

fn schema_type_allows_object(schema_type: Option<&Value>) -> bool {
    schema_type.and_then(Value::as_str) == Some("object")
        || schema_type
            .and_then(Value::as_array)
            .is_some_and(|types| types.iter().any(|value| value.as_str() == Some("object")))
}

fn strict_instance_object_reference_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "additionalProperties": false,
        "required": ["object_type", "object_id", "committed_revision"],
        "properties": {
            "object_type": {"type": "string", "minLength": 1, "maxLength": 128},
            "object_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "committed_revision": {"type": ["integer", "null"], "minimum": 1}
        }
    })
}

struct ContentToolBuildContext<'a> {
    component_id: &'a str,
    package_id: &'a str,
    provider_module: &'a str,
    manual_ref: &'a str,
    workspace_scopes: &'a [YichenToolWorkspaceScope],
    identity_kinds: &'a [YichenToolIdentityKind],
    schemas: &'a EmbeddedAuthorSchemas,
}

fn build_content_tool(
    context: &ContentToolBuildContext<'_>,
    source: &ComponentContentToolDefinition,
) -> Result<YichenToolDefinition, ComponentToolCatalogError> {
    if !source
        .tool_id
        .starts_with(&format!("{}.", context.package_id))
    {
        return Err(ComponentToolCatalogError::ToolPackageMismatch);
    }
    let input_schema = schema_for(
        context.schemas,
        context.component_id,
        &source.input_schema_ref,
    )?;
    let output_schema = schema_for(
        context.schemas,
        context.component_id,
        &source.output_schema_ref,
    )?;
    validate_runtime_schema_contract(source.runtime_kind, &input_schema, &output_schema)?;
    let (side_effect, risk, timeout_ms, max_concurrency) = match source.mode {
        ComponentContentToolMode::Read => {
            let risk = match source.confirmation_policy {
                ComponentConfirmationPolicy::NotRequired => ConfirmationRisk::Routine,
                ComponentConfirmationPolicy::BeforeExecution => ConfirmationRisk::Consequential,
            };
            (YichenToolSideEffect::Read, risk, 3_000, 4)
        }
        ComponentContentToolMode::Write => (
            YichenToolSideEffect::Write,
            ConfirmationRisk::Consequential,
            5_000,
            1,
        ),
    };
    let confirmation_policy = match source.confirmation_policy {
        ComponentConfirmationPolicy::NotRequired => YichenToolConfirmationPolicy::NotRequired,
        ComponentConfirmationPolicy::BeforeExecution => {
            YichenToolConfirmationPolicy::BeforeExecution
        }
    };
    let mut required_permissions = source.required_permissions.clone();
    required_permissions.sort();
    Ok(YichenToolDefinition {
        tool_id: source.tool_id.clone(),
        package_id: context.package_id.to_owned(),
        version: source.version.clone(),
        display_name: source.tool_id.clone(),
        summary: source.purpose.clone(),
        input_schema,
        output_schema,
        execution_mode: YichenToolExecutionMode::Immediate,
        side_effect,
        risk,
        confirmation_policy,
        workspace_scopes: context.workspace_scopes.to_vec(),
        identity_kinds: context.identity_kinds.to_vec(),
        required_permissions,
        execution_limits: Some(YichenToolExecutionLimits {
            timeout_ms,
            max_result_bytes: source.max_result_bytes,
            max_concurrency,
        }),
        manual_ref: context.manual_ref.to_owned(),
        provider_module: context.provider_module.to_owned(),
    })
}

fn schema_for(
    schemas: &BTreeMap<(String, String), Value>,
    component_id: &str,
    schema_ref: &str,
) -> Result<Value, ComponentToolCatalogError> {
    schemas
        .get(&(component_id.to_owned(), schema_ref.to_owned()))
        .cloned()
        .ok_or(ComponentToolCatalogError::ReferencedSchemaMissing)
}

fn validate_runtime_schema_contract(
    runtime_kind: ComponentContentToolRuntimeKind,
    input: &Value,
    output: &Value,
) -> Result<(), ComponentToolCatalogError> {
    let compatible = match runtime_kind {
        ComponentContentToolRuntimeKind::RichDocumentInspect => {
            object_schema_has_exact_shape(
                input,
                &["instance_id"],
                &["end", "instance_id", "max_chars", "start"],
            ) && object_schema_has_exact_shape(
                output,
                &[
                    "format_id",
                    "instance_id",
                    "revision",
                    "text",
                    "title",
                    "truncated",
                ],
                &[
                    "format_id",
                    "instance_id",
                    "revision",
                    "text",
                    "title",
                    "truncated",
                ],
            ) && property_has_exact_types(input, "instance_id", &["string"])
                && property_has_exact_types(input, "start", &["integer"])
                && property_has_exact_types(input, "end", &["integer", "null"])
                && property_has_exact_types(input, "max_chars", &["integer"])
                && property_has_exact_types(output, "instance_id", &["string"])
                && property_has_exact_types(output, "revision", &["integer"])
                && unsigned_constraint(output, "revision", "minimum") == Some(1)
                && property_has_exact_types(output, "title", &["null", "string"])
                && property_has_exact_types(output, "format_id", &["string"])
                && property_has_exact_types(output, "text", &["string"])
                && property_has_exact_types(output, "truncated", &["boolean"])
                && unsigned_constraint(input, "start", "minimum") == Some(0)
                && unsigned_constraint(input, "end", "minimum") == Some(0)
                && unsigned_constraint(input, "max_chars", "minimum") == Some(1)
                && unsigned_constraint(input, "max_chars", "maximum") == Some(32_768)
        }
        ComponentContentToolRuntimeKind::RichDocumentPatch => {
            object_schema_has_exact_shape(
                input,
                &["expected_revision", "instance_id", "patch"],
                &["expected_revision", "instance_id", "patch"],
            ) && queued_output_schema_is_compatible(output, false)
                && property_has_exact_types(input, "instance_id", &["string"])
                && property_has_exact_types(input, "expected_revision", &["integer"])
                && unsigned_constraint(input, "expected_revision", "minimum") == Some(1)
                && rich_document_patch_payload_schema_is_compatible(input)
        }
        ComponentContentToolRuntimeKind::InstanceCommand => {
            object_schema_has_exact_shape(
                input,
                &["command", "expected_revision", "instance_id"],
                &["command", "expected_revision", "instance_id"],
            ) && property_has_exact_types(input, "command", &["object"])
                && property_has_exact_types(input, "instance_id", &["string"])
                && property_has_exact_types(input, "expected_revision", &["integer"])
                && unsigned_constraint(input, "expected_revision", "minimum") == Some(1)
                && queued_output_schema_is_compatible(output, true)
        }
    };
    if compatible {
        Ok(())
    } else {
        Err(ComponentToolCatalogError::RuntimeSchemaMismatch)
    }
}

fn queued_output_schema_is_compatible(schema: &Value, includes_component: bool) -> bool {
    let mut fields = vec!["expected_revision", "instance_id", "patch_id", "status"];
    if includes_component {
        fields = vec![
            "command_id",
            "component_id",
            "expected_revision",
            "instance_id",
            "status",
        ];
    }
    object_schema_has_exact_shape(schema, &fields, &fields)
        && schema
            .pointer("/properties/status/const")
            .and_then(Value::as_str)
            == Some("queued")
        && property_has_exact_types(schema, "instance_id", &["string"])
        && property_has_exact_types(schema, "expected_revision", &["integer"])
        && unsigned_constraint(schema, "expected_revision", "minimum") == Some(1)
        && if includes_component {
            property_has_exact_types(schema, "component_id", &["string"])
                && property_has_exact_types(schema, "command_id", &["string"])
        } else {
            property_has_exact_types(schema, "patch_id", &["string"])
        }
}

fn object_schema_has_exact_shape(schema: &Value, required: &[&str], properties: &[&str]) -> bool {
    if schema.get("type").and_then(Value::as_str) != Some("object")
        || schema.get("additionalProperties").and_then(Value::as_bool) != Some(false)
    {
        return false;
    }
    let Some(actual_required) = schema.get("required").and_then(Value::as_array) else {
        return false;
    };
    if actual_required.len() != required.len() {
        return false;
    }
    let actual_required = actual_required
        .iter()
        .filter_map(Value::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let expected_required = required
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let Some(actual_properties) = schema.get("properties").and_then(Value::as_object) else {
        return false;
    };
    let actual_properties = actual_properties
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let expected_properties = properties
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    actual_required == expected_required && actual_properties == expected_properties
}

fn property_has_exact_types(schema: &Value, property: &str, expected: &[&str]) -> bool {
    let Some(value) = schema.pointer(&format!("/properties/{property}/type")) else {
        return false;
    };
    let actual = if let Some(single) = value.as_str() {
        std::iter::once(single).collect::<std::collections::BTreeSet<_>>()
    } else if let Some(types) = value.as_array() {
        if types.len() != expected.len() || types.iter().any(|value| !value.is_string()) {
            return false;
        }
        types
            .iter()
            .filter_map(Value::as_str)
            .collect::<std::collections::BTreeSet<_>>()
    } else {
        return false;
    };
    actual
        == expected
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
}

fn unsigned_constraint(schema: &Value, property: &str, keyword: &str) -> Option<u64> {
    schema
        .pointer(&format!("/properties/{property}/{keyword}"))
        .and_then(Value::as_u64)
}

fn rich_document_patch_payload_schema_is_compatible(schema: &Value) -> bool {
    let Some(variants) = schema
        .pointer("/properties/patch/oneOf")
        .and_then(Value::as_array)
    else {
        return false;
    };
    if variants.is_empty() || variants.len() > 4 {
        return false;
    }
    let mut kinds = std::collections::BTreeSet::new();
    variants.iter().all(|variant| {
        let Some(kind) = variant
            .pointer("/properties/kind/const")
            .and_then(Value::as_str)
        else {
            return false;
        };
        if !kinds.insert(kind) {
            return false;
        }
        let fields = match kind {
            "append_text" | "replace_selection" => vec!["kind", "text"],
            "replace_text" => vec!["kind", "replace_all", "replacement", "search"],
            "replace_document" => vec!["kind", "text", "title"],
            _ => return false,
        };
        object_schema_has_exact_shape(variant, &fields, &fields)
            && match kind {
                "append_text" | "replace_selection" => {
                    property_has_exact_types(variant, "text", &["string"])
                }
                "replace_text" => {
                    property_has_exact_types(variant, "search", &["string"])
                        && property_has_exact_types(variant, "replacement", &["string"])
                        && property_has_exact_types(variant, "replace_all", &["boolean"])
                }
                "replace_document" => {
                    property_has_exact_types(variant, "title", &["null", "string"])
                        && property_has_exact_types(variant, "text", &["string"])
                }
                _ => false,
            }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentToolCatalogError {
    EmbeddedAuthorSourcesInvalid,
    GeneratedPackageInvalid,
    JournalPackageMissing,
    ReferencedSchemaMissing,
    RuntimeBindingDuplicate,
    RuntimeSchemaMismatch,
    ToolPackageMismatch,
}

impl fmt::Display for ComponentToolCatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen component tool catalog error: {self:?}")
    }
}

impl std::error::Error for ComponentToolCatalogError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_tool_discloses_the_exact_normalized_author_wrapper() {
        let package = component_runtime_tool_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == COMPONENT_INSTANCE_STATUS_TOOL_ID)
            .expect("status tool");
        let properties = tool.output_schema["properties"]
            .as_object()
            .expect("status properties");
        let required = tool.output_schema["required"]
            .as_array()
            .expect("required fields")
            .iter()
            .filter_map(Value::as_str)
            .collect::<std::collections::BTreeSet<_>>();

        assert_eq!(tool.output_schema["additionalProperties"], false);
        assert_eq!(properties.len(), 7);
        assert_eq!(required, properties.keys().map(String::as_str).collect());
        assert_eq!(
            properties["projection"]["maxProperties"],
            yichen_contracts::COMPONENT_STATUS_MAX_PROJECTION_FIELDS
        );
        assert!(properties["projection"]["anyOf"].as_array().is_some());
        assert_recursively_closed_object_schemas(&tool.output_schema);
        assert_eq!(
            tool.execution_limits
                .as_ref()
                .expect("status execution limits")
                .max_result_bytes,
            COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES
        );
        assert!(
            COMPONENT_MAX_STATUS_BYTES + COMPONENT_STATUS_TOOL_WRAPPER_RESERVE_BYTES
                <= tool
                    .execution_limits
                    .as_ref()
                    .expect("status execution limits")
                    .max_result_bytes
        );
        package.validate().expect("valid runtime tool package");
    }

    #[test]
    fn list_tool_declares_strict_bounded_summary_items_and_cursor() {
        let package = component_runtime_tool_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == COMPONENT_INSTANCE_LIST_TOOL_ID)
            .expect("list tool");
        let items = &tool.output_schema["properties"]["instances"]["items"];
        let properties = items["properties"].as_object().expect("item properties");
        let required = items["required"]
            .as_array()
            .expect("item required")
            .iter()
            .filter_map(Value::as_str)
            .collect::<std::collections::BTreeSet<_>>();

        assert_eq!(items["additionalProperties"], false);
        assert_eq!(properties.len(), 6);
        assert_eq!(required, properties.keys().map(String::as_str).collect());
        assert!(properties.get("projection").is_none());
        assert_eq!(
            tool.output_schema["properties"]["instances"]["maxItems"],
            64
        );
        assert_eq!(tool.input_schema["properties"]["limit"]["maximum"], 64);
        assert_eq!(
            tool.output_schema["required"],
            json!(["instances", "next_cursor"])
        );
        assert_recursively_closed_object_schemas(&tool.output_schema);
        package.validate().expect("valid runtime tool package");
    }

    #[test]
    fn patch_status_tool_has_a_closed_bounded_terminal_outcome_contract() {
        let package = component_content_runtime_tool_package();
        let tool = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID)
            .expect("patch status tool");

        assert_eq!(
            tool.input_schema["required"],
            json!(["instance_id", "patch_id"])
        );
        assert_eq!(tool.input_schema["additionalProperties"], false);
        assert_eq!(tool.output_schema["additionalProperties"], false);
        assert_eq!(
            tool.output_schema["properties"]["status"]["enum"],
            json!(["queued", "applied", "rejected"])
        );
        assert_eq!(tool.output_schema["properties"]["cause"]["maxLength"], 192);
        assert_recursively_closed_object_schemas(&tool.output_schema);
        package.validate().expect("valid patch outcome package");
    }

    fn assert_recursively_closed_object_schemas(schema: &Value) {
        let Some(object) = schema.as_object() else {
            return;
        };
        if schema_type_allows_object(object.get("type")) {
            assert_eq!(
                object.get("additionalProperties"),
                Some(&Value::Bool(false)),
                "object schema is open: {schema}"
            );
        }
        if let Some(properties) = object.get("properties").and_then(Value::as_object) {
            for child in properties.values() {
                assert_recursively_closed_object_schemas(child);
            }
        }
        if let Some(items) = object.get("items") {
            assert_recursively_closed_object_schemas(items);
        }
        for keyword in ["allOf", "anyOf", "oneOf"] {
            if let Some(variants) = object.get(keyword).and_then(Value::as_array) {
                for variant in variants {
                    assert_recursively_closed_object_schemas(variant);
                }
            }
        }
    }

    #[test]
    fn runtime_kind_rejects_schemas_that_are_wider_or_missing_bridge_fields() {
        let inspect_input = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["instance_id"],
            "properties": {
                "instance_id": {"type": "string"},
                "start": {"type": "integer", "minimum": 0},
                "end": {"type": ["integer", "null"], "minimum": 0},
                "max_chars": {"type": "integer", "minimum": 1, "maximum": 32768}
            }
        });
        let inspect_output = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["instance_id", "revision", "title", "format_id", "text", "truncated"],
            "properties": {
                "instance_id": {"type": "string"},
                "revision": {"type": "integer", "minimum": 1},
                "title": {"type": ["string", "null"]},
                "format_id": {"type": "string"},
                "text": {"type": "string"},
                "truncated": {"type": "boolean"}
            }
        });
        validate_runtime_schema_contract(
            ComponentContentToolRuntimeKind::RichDocumentInspect,
            &inspect_input,
            &inspect_output,
        )
        .expect("exact inspect bridge");

        let mut wider_input = inspect_input;
        wider_input["additionalProperties"] = Value::Bool(true);
        assert_eq!(
            validate_runtime_schema_contract(
                ComponentContentToolRuntimeKind::RichDocumentInspect,
                &wider_input,
                &inspect_output,
            ),
            Err(ComponentToolCatalogError::RuntimeSchemaMismatch)
        );
        let mut nullable_instance_input = wider_input;
        nullable_instance_input["additionalProperties"] = Value::Bool(false);
        nullable_instance_input["properties"]["instance_id"]["type"] = json!(["string", "null"]);
        assert_eq!(
            validate_runtime_schema_contract(
                ComponentContentToolRuntimeKind::RichDocumentInspect,
                &nullable_instance_input,
                &inspect_output,
            ),
            Err(ComponentToolCatalogError::RuntimeSchemaMismatch)
        );
        let command_input = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["instance_id", "expected_revision", "command"],
            "properties": {
                "instance_id": {"type": "string"},
                "expected_revision": {"type": "integer", "minimum": 1},
                "command": {"type": "string"}
            }
        });
        let command_output = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["status", "component_id", "instance_id", "expected_revision", "command_id"],
            "properties": {
                "status": {"const": "queued"},
                "component_id": {"type": "string"},
                "instance_id": {"type": "string"},
                "expected_revision": {"type": "integer", "minimum": 1},
                "command_id": {"type": "string"}
            }
        });
        assert_eq!(
            validate_runtime_schema_contract(
                ComponentContentToolRuntimeKind::InstanceCommand,
                &command_input,
                &command_output,
            ),
            Err(ComponentToolCatalogError::RuntimeSchemaMismatch)
        );
    }

    #[test]
    fn component_content_packages_are_valid_sorted_and_manifest_derived() {
        let bindings = component_content_tool_runtime_bindings().expect("runtime bindings");
        assert!(
            !bindings
                .iter()
                .any(|binding| binding.component_id == "yichen.journal")
        );
        assert!(
            bindings
                .windows(2)
                .all(|pair| pair[0].tool_id < pair[1].tool_id)
        );
        let bindings = runtime_bindings_from_manifests(&[crate::system_journal_author_manifest()])
            .expect("generic rich-document runtime fixture");
        assert_eq!(
            bindings
                .iter()
                .find(|binding| binding.tool_id == JOURNAL_CONTENT_INSPECT_TOOL_ID)
                .expect("journal inspect binding")
                .runtime_kind,
            ComponentContentToolRuntimeKind::RichDocumentInspect
        );
        assert_eq!(
            bindings
                .iter()
                .find(|binding| binding.tool_id == JOURNAL_CONTENT_PATCH_TOOL_ID)
                .expect("journal patch binding")
                .runtime_kind,
            ComponentContentToolRuntimeKind::RichDocumentPatch
        );
        let packages = component_tool_packages().expect("component tool packages");
        assert!(
            packages
                .windows(2)
                .all(|pair| pair[0].package_id < pair[1].package_id)
        );
        for package in packages {
            package.validate().expect("valid component tool package");
        }
        let manifest = crate::system_journal_author_manifest();
        let package = journal_content_tool_package().expect("journal content package");
        assert_eq!(package.version, manifest.component_version);
        assert!(
            package
                .tools
                .windows(2)
                .all(|pair| pair[0].tool_id < pair[1].tool_id)
        );
        let inspect_source = manifest
            .content
            .content_tools
            .iter()
            .find(|tool| tool.tool_id == JOURNAL_CONTENT_INSPECT_TOOL_ID)
            .expect("inspect author definition");
        let inspect = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == JOURNAL_CONTENT_INSPECT_TOOL_ID)
            .expect("inspect tool");
        assert_eq!(inspect.version, inspect_source.version);
        assert_eq!(inspect.summary, inspect_source.purpose);
        assert_eq!(
            inspect.required_permissions,
            inspect_source.required_permissions
        );
        assert_eq!(inspect.side_effect, YichenToolSideEffect::Read);
        assert_eq!(
            inspect.input_schema,
            serde_json::from_str::<Value>(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/retired-journal/schemas/document-inspect.input.schema.json"
            )))
            .expect("inspect input schema")
        );
        assert_eq!(
            inspect.output_schema,
            serde_json::from_str::<Value>(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/retired-journal/schemas/document-inspect.output.schema.json"
            )))
            .expect("inspect output schema")
        );

        let patch_source = manifest
            .content
            .content_tools
            .iter()
            .find(|tool| tool.tool_id == JOURNAL_CONTENT_PATCH_TOOL_ID)
            .expect("patch author definition");
        let patch = package
            .tools
            .iter()
            .find(|tool| tool.tool_id == JOURNAL_CONTENT_PATCH_TOOL_ID)
            .expect("patch tool");
        assert_eq!(patch.version, patch_source.version);
        assert_eq!(patch.summary, patch_source.purpose);
        assert_eq!(
            patch.required_permissions,
            patch_source.required_permissions
        );
        assert_eq!(patch.side_effect, YichenToolSideEffect::Write);
        assert_eq!(
            patch.confirmation_policy,
            YichenToolConfirmationPolicy::BeforeExecution
        );
        assert_eq!(
            patch
                .execution_limits
                .as_ref()
                .expect("patch limits")
                .max_result_bytes,
            patch_source.max_result_bytes
        );
        assert_eq!(
            patch.input_schema,
            serde_json::from_str::<Value>(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/retired-journal/schemas/document-patch.input.schema.json"
            )))
            .expect("patch input schema")
        );
        assert_eq!(
            patch.output_schema,
            serde_json::from_str::<Value>(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/retired-journal/schemas/document-patch.output.schema.json"
            )))
            .expect("patch output schema")
        );
    }
}
