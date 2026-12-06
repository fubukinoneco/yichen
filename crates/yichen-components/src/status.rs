use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::OnceLock;

use serde_json::Value;
use yichen_contracts::{
    COMPONENT_STATUS_DERIVED_PROJECTION_FIELDS, COMPONENT_STATUS_TOP_LEVEL_PROJECTION_FIELDS,
    ComponentAuthorManifest, InstanceOwnerKind, InstanceRuntimeEntry, InstanceSafeField,
    InstanceSafeFieldValue, InstanceStatusDraft, InstanceStatusSnapshot,
    NormalizedAuthorComponentStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentStatusProjectionErrorKind {
    InvalidManifest,
    InvalidStatus,
    OwnerMismatch,
    StatusInstanceMismatch,
    SafeFieldNamespaceInvalid,
    ReservedSafeField,
    SafeFieldNotDeclared,
    SafeFieldMissing,
    StatusSchemaInvalid,
    StatusSchemaMismatch,
    StatusTooLarge,
    SerializationFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentStatusProjectionError {
    kind: ComponentStatusProjectionErrorKind,
}

impl ComponentStatusProjectionError {
    const fn new(kind: ComponentStatusProjectionErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ComponentStatusProjectionErrorKind {
        self.kind
    }
}

impl fmt::Display for ComponentStatusProjectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "component status projection failed: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ComponentStatusProjectionError {}

const STATUS_SCHEMA_ROOT_KEYWORDS: &[&str] = &[
    "$comment",
    "$id",
    "$schema",
    "additionalProperties",
    "description",
    "maxProperties",
    "minProperties",
    "properties",
    "required",
    "title",
    "type",
];
const STATUS_SCHEMA_VALUE_KEYWORDS: &[&str] = &[
    "$comment",
    "additionalProperties",
    "const",
    "description",
    "enum",
    "items",
    "maxItems",
    "maxLength",
    "maximum",
    "maxProperties",
    "minItems",
    "minLength",
    "minimum",
    "minProperties",
    "properties",
    "required",
    "title",
    "type",
];
const STATUS_SCHEMA_MAX_ENUM_VALUES: usize = 128;

pub(crate) fn validate_author_status_schema(
    manifest: &ComponentAuthorManifest,
    schema: &Value,
) -> Result<(), ComponentStatusProjectionError> {
    manifest.validate().map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::InvalidManifest)
    })?;
    validate_status_schema_node(schema, true)?;
    let object = schema.as_object().ok_or_else(status_schema_invalid)?;
    if object.get("type").and_then(Value::as_str) != Some("object")
        || object.get("additionalProperties").and_then(Value::as_bool) != Some(false)
    {
        return Err(status_schema_invalid());
    }
    let properties = object
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(status_schema_invalid)?;
    let required_values = object
        .get("required")
        .and_then(Value::as_array)
        .ok_or_else(status_schema_invalid)?;
    let required = required_values
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(status_schema_invalid)?;
    let required_set = required.iter().copied().collect::<BTreeSet<_>>();
    let declared_set = manifest
        .instance_rules
        .status_summary
        .fields
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let property_set = properties
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if required.len() != required_set.len()
        || required_set != declared_set
        || property_set != declared_set
    {
        return Err(status_schema_invalid());
    }
    Ok(())
}

fn validate_projection_against_embedded_schema(
    manifest: &ComponentAuthorManifest,
    projection: &BTreeMap<String, Value>,
) -> Result<(), ComponentStatusProjectionError> {
    static SCHEMAS: OnceLock<
        Result<crate::authoring::EmbeddedAuthorSchemas, crate::authoring::ComponentAuthoringError>,
    > = OnceLock::new();
    let schemas = SCHEMAS
        .get_or_init(|| {
            let schemas = crate::authoring::embedded_author_schema_values()?;
            #[cfg(any(test, feature = "legacy-test-fixtures"))]
            let schemas = {
                let mut schemas = schemas;
                schemas.extend(crate::test_fixtures::journal_schema_values());
                schemas
            };
            Ok(schemas)
        })
        .as_ref()
        .map_err(|_| status_schema_invalid())?;
    let status_definition = &manifest.instance_rules.status_summary;
    let schema = schemas
        .get(&(
            manifest.component_id.clone(),
            status_definition.schema_ref.clone(),
        ))
        .ok_or_else(status_schema_invalid)?;
    validate_author_status_schema(manifest, schema)?;
    let value = serde_json::to_value(projection).map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::SerializationFailed)
    })?;
    if status_schema_accepts_value(schema, &value) {
        Ok(())
    } else {
        Err(ComponentStatusProjectionError::new(
            ComponentStatusProjectionErrorKind::StatusSchemaMismatch,
        ))
    }
}

fn validate_status_schema_node(
    schema: &Value,
    root: bool,
) -> Result<(), ComponentStatusProjectionError> {
    let object = schema.as_object().ok_or_else(status_schema_invalid)?;
    let allowed = if root {
        STATUS_SCHEMA_ROOT_KEYWORDS
    } else {
        STATUS_SCHEMA_VALUE_KEYWORDS
    };
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(status_schema_invalid());
    }
    for annotation in ["$comment", "$id", "$schema", "description", "title"] {
        if object
            .get(annotation)
            .is_some_and(|value| !value.is_string())
        {
            return Err(status_schema_invalid());
        }
    }
    if let Some(schema_type) = object.get("type") {
        validate_status_schema_types(schema_type)?;
    } else if !root && !object.contains_key("const") && !object.contains_key("enum") {
        return Err(status_schema_invalid());
    }
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or_else(status_schema_invalid)?;
        if values.is_empty()
            || values.len() > STATUS_SCHEMA_MAX_ENUM_VALUES
            || values
                .iter()
                .enumerate()
                .any(|(index, value)| values[..index].contains(value))
        {
            return Err(status_schema_invalid());
        }
    }
    validate_non_negative_schema_pair(object, "minLength", "maxLength")?;
    validate_non_negative_schema_pair(object, "minItems", "maxItems")?;
    validate_non_negative_schema_pair(object, "minProperties", "maxProperties")?;
    validate_numeric_schema_pair(object, "minimum", "maximum")?;
    if let Some(additional) = object.get("additionalProperties") {
        if !additional.is_boolean() {
            return Err(status_schema_invalid());
        }
    }
    if let Some(items) = object.get("items") {
        validate_status_schema_node(items, false)?;
    }
    let properties = object.get("properties");
    if let Some(properties) = properties {
        let properties = properties.as_object().ok_or_else(status_schema_invalid)?;
        if properties.len() > yichen_contracts::COMPONENT_STATUS_MAX_PROJECTION_FIELDS {
            return Err(status_schema_invalid());
        }
        for child in properties.values() {
            validate_status_schema_node(child, false)?;
        }
    }
    if let Some(required) = object.get("required") {
        let required = required.as_array().ok_or_else(status_schema_invalid)?;
        let names = required
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(status_schema_invalid)?;
        let unique = names.iter().copied().collect::<BTreeSet<_>>();
        let property_names = properties
            .and_then(Value::as_object)
            .map(|properties| {
                properties
                    .keys()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>()
            })
            .unwrap_or_default();
        if names.len() != unique.len() || !unique.is_subset(&property_names) {
            return Err(status_schema_invalid());
        }
    }
    Ok(())
}

fn validate_status_schema_types(value: &Value) -> Result<(), ComponentStatusProjectionError> {
    let values = if let Some(value) = value.as_str() {
        vec![value]
    } else {
        value
            .as_array()
            .ok_or_else(status_schema_invalid)?
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(status_schema_invalid)?
    };
    let unique = values.iter().copied().collect::<BTreeSet<_>>();
    if values.is_empty()
        || values.len() != unique.len()
        || values.iter().any(|value| {
            !matches!(
                *value,
                "array" | "boolean" | "integer" | "null" | "number" | "object" | "string"
            )
        })
    {
        return Err(status_schema_invalid());
    }
    Ok(())
}

fn validate_non_negative_schema_pair(
    object: &serde_json::Map<String, Value>,
    minimum_key: &str,
    maximum_key: &str,
) -> Result<(), ComponentStatusProjectionError> {
    let minimum = object
        .get(minimum_key)
        .map(Value::as_u64)
        .transpose_option()?;
    let maximum = object
        .get(maximum_key)
        .map(Value::as_u64)
        .transpose_option()?;
    if minimum
        .zip(maximum)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(status_schema_invalid());
    }
    Ok(())
}

fn validate_numeric_schema_pair(
    object: &serde_json::Map<String, Value>,
    minimum_key: &str,
    maximum_key: &str,
) -> Result<(), ComponentStatusProjectionError> {
    let minimum = object
        .get(minimum_key)
        .map(Value::as_f64)
        .transpose_option()?;
    let maximum = object
        .get(maximum_key)
        .map(Value::as_f64)
        .transpose_option()?;
    if minimum
        .zip(maximum)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(status_schema_invalid());
    }
    Ok(())
}

trait TransposeSchemaOption<T> {
    fn transpose_option(self) -> Result<Option<T>, ComponentStatusProjectionError>;
}

impl<T> TransposeSchemaOption<T> for Option<Option<T>> {
    fn transpose_option(self) -> Result<Option<T>, ComponentStatusProjectionError> {
        match self {
            None => Ok(None),
            Some(Some(value)) => Ok(Some(value)),
            Some(None) => Err(status_schema_invalid()),
        }
    }
}

fn status_schema_accepts_value(schema: &Value, value: &Value) -> bool {
    let Some(object) = schema.as_object() else {
        return false;
    };
    if object
        .get("const")
        .is_some_and(|expected| expected != value)
        || object
            .get("enum")
            .and_then(Value::as_array)
            .is_some_and(|values| !values.contains(value))
        || object
            .get("type")
            .is_some_and(|types| !status_schema_type_accepts(types, value))
    {
        return false;
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as u64;
        if object
            .get("minLength")
            .and_then(Value::as_u64)
            .is_some_and(|minimum| length < minimum)
            || object
                .get("maxLength")
                .and_then(Value::as_u64)
                .is_some_and(|maximum| length > maximum)
        {
            return false;
        }
    }
    if let Some(number) = value.as_f64() {
        if object
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|minimum| number < minimum)
            || object
                .get("maximum")
                .and_then(Value::as_f64)
                .is_some_and(|maximum| number > maximum)
        {
            return false;
        }
    }
    if let Some(values) = value.as_array() {
        let length = values.len() as u64;
        if object
            .get("minItems")
            .and_then(Value::as_u64)
            .is_some_and(|minimum| length < minimum)
            || object
                .get("maxItems")
                .and_then(Value::as_u64)
                .is_some_and(|maximum| length > maximum)
            || object.get("items").is_some_and(|items| {
                values
                    .iter()
                    .any(|value| !status_schema_accepts_value(items, value))
            })
        {
            return false;
        }
    }
    if let Some(value_object) = value.as_object() {
        let length = value_object.len() as u64;
        let properties = object.get("properties").and_then(Value::as_object);
        if object
            .get("minProperties")
            .and_then(Value::as_u64)
            .is_some_and(|minimum| length < minimum)
            || object
                .get("maxProperties")
                .and_then(Value::as_u64)
                .is_some_and(|maximum| length > maximum)
            || object
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(|required| {
                    required
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|field| !value_object.contains_key(field))
                })
            || properties.is_some_and(|properties| {
                properties.iter().any(|(field, child_schema)| {
                    value_object
                        .get(field)
                        .is_some_and(|child| !status_schema_accepts_value(child_schema, child))
                })
            })
            || object.get("additionalProperties").and_then(Value::as_bool) == Some(false)
                && value_object.keys().any(|field| {
                    !properties.is_some_and(|properties| properties.contains_key(field))
                })
        {
            return false;
        }
    }
    true
}

fn status_schema_type_accepts(types: &Value, value: &Value) -> bool {
    let accepts = |schema_type: &str| match schema_type {
        "array" => value.is_array(),
        "boolean" => value.is_boolean(),
        "integer" => value
            .as_f64()
            .is_some_and(|number| number.is_finite() && number.fract() == 0.0),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "object" => value.is_object(),
        "string" => value.is_string(),
        _ => false,
    };
    types.as_str().is_some_and(accepts)
        || types
            .as_array()
            .is_some_and(|types| types.iter().filter_map(Value::as_str).any(accepts))
}

fn status_schema_invalid() -> ComponentStatusProjectionError {
    ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::StatusSchemaInvalid)
}

pub fn validate_author_component_status(
    manifest: &ComponentAuthorManifest,
    status: &InstanceStatusDraft,
) -> Result<(), ComponentStatusProjectionError> {
    let projection = validate_author_component_status_projection(manifest, status)?;
    validate_projection_against_embedded_schema(manifest, &projection)
}

/// The schema must be resolved by the host from the same immutable author
/// source. This validator does not register a component or authorize a caller.
pub fn validate_author_component_status_with_schema(
    manifest: &ComponentAuthorManifest,
    status: &InstanceStatusDraft,
    schema: &Value,
) -> Result<(), ComponentStatusProjectionError> {
    let projection = validate_author_component_status_projection(manifest, status)?;
    validate_author_status_schema(manifest, schema)?;
    let value = serde_json::to_value(projection).map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::SerializationFailed)
    })?;
    if status_schema_accepts_value(schema, &value) {
        Ok(())
    } else {
        Err(ComponentStatusProjectionError::new(
            ComponentStatusProjectionErrorKind::StatusSchemaMismatch,
        ))
    }
}

fn validate_author_component_status_projection(
    manifest: &ComponentAuthorManifest,
    status: &InstanceStatusDraft,
) -> Result<BTreeMap<String, Value>, ComponentStatusProjectionError> {
    manifest.validate().map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::InvalidManifest)
    })?;
    status.validate().map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::InvalidStatus)
    })?;
    validate_safe_fields(manifest, &status.safe_fields)?;
    let serialized = serde_json::to_vec(status).map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::SerializationFailed)
    })?;
    if serialized.len() > manifest.instance_rules.status_summary.max_bytes as usize {
        return Err(ComponentStatusProjectionError::new(
            ComponentStatusProjectionErrorKind::StatusTooLarge,
        ));
    }
    normalize_draft(manifest, status)
}

pub fn normalize_author_component_status(
    manifest: &ComponentAuthorManifest,
    entry: &InstanceRuntimeEntry,
) -> Result<NormalizedAuthorComponentStatus, ComponentStatusProjectionError> {
    manifest.validate().map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::InvalidManifest)
    })?;
    entry.validate().map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::InvalidStatus)
    })?;
    if entry.instance.owner_kind != InstanceOwnerKind::Component
        || entry.instance.owner_id != manifest.component_id
    {
        return Err(ComponentStatusProjectionError::new(
            ComponentStatusProjectionErrorKind::OwnerMismatch,
        ));
    }

    let projection = entry
        .status
        .as_ref()
        .map(|status| normalize_snapshot(manifest, entry, status))
        .transpose()?;
    if let Some(projection) = &projection {
        let serialized = serde_json::to_vec(projection).map_err(|_| {
            ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::SerializationFailed,
            )
        })?;
        if serialized.len() > manifest.instance_rules.status_summary.max_bytes as usize {
            return Err(ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::StatusTooLarge,
            ));
        }
    }

    let normalized = NormalizedAuthorComponentStatus {
        schema_version: manifest.instance_rules.status_summary.schema_version,
        component_id: manifest.component_id.clone(),
        instance_id: entry.instance.instance_id.clone(),
        instance_revision: entry.instance.revision,
        lifecycle_state: entry.instance.lifecycle,
        status_revision: entry.status.as_ref().map(|status| status.revision),
        projection,
    };
    normalized.validate().map_err(|_| {
        ComponentStatusProjectionError::new(ComponentStatusProjectionErrorKind::InvalidStatus)
    })?;
    Ok(normalized)
}

fn normalize_snapshot(
    manifest: &ComponentAuthorManifest,
    entry: &InstanceRuntimeEntry,
    status: &InstanceStatusSnapshot,
) -> Result<BTreeMap<String, Value>, ComponentStatusProjectionError> {
    if status.instance_id != entry.instance.instance_id {
        return Err(ComponentStatusProjectionError::new(
            ComponentStatusProjectionErrorKind::StatusInstanceMismatch,
        ));
    }
    let draft = InstanceStatusDraft {
        title: status.title.clone(),
        summary: status.summary.clone(),
        dirty: status.dirty,
        current_object_ref: status.current_object_ref.clone(),
        selection_ref: status.selection_ref.clone(),
        safe_fields: status.safe_fields.clone(),
        available_commands: status.available_commands.clone(),
    };
    let projection = normalize_draft(manifest, &draft)?;
    validate_projection_against_embedded_schema(manifest, &projection)?;
    Ok(projection)
}

fn normalize_draft(
    manifest: &ComponentAuthorManifest,
    status: &InstanceStatusDraft,
) -> Result<BTreeMap<String, Value>, ComponentStatusProjectionError> {
    validate_safe_fields(manifest, &status.safe_fields)?;
    let component_prefix = format!("{}.", manifest.component_id);
    let safe_fields = status
        .safe_fields
        .iter()
        .map(|field| {
            let suffix = field
                .key
                .strip_prefix(&component_prefix)
                .expect("validated component status field prefix");
            (suffix, safe_field_value(&field.value))
        })
        .collect::<BTreeMap<_, _>>();
    let mut projection = BTreeMap::new();
    for field in &manifest.instance_rules.status_summary.fields {
        let value = match field.as_str() {
            "title" => serde_json::to_value(&status.title),
            "summary" => serde_json::to_value(&status.summary),
            "dirty" => serde_json::to_value(status.dirty),
            "current_object_reference" => serde_json::to_value(&status.current_object_ref),
            "selection_reference" => serde_json::to_value(&status.selection_ref),
            "available_commands" => serde_json::to_value(&status.available_commands),
            "draft_presence" => serde_json::to_value(status.dirty),
            component_field => Ok(safe_fields
                .get(component_field)
                .expect("validated component status field coverage")
                .clone()),
        }
        .map_err(|_| {
            ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::SerializationFailed,
            )
        })?;
        projection.insert(field.clone(), value);
    }
    Ok(projection)
}

fn validate_safe_fields(
    manifest: &ComponentAuthorManifest,
    safe_fields: &[InstanceSafeField],
) -> Result<(), ComponentStatusProjectionError> {
    let component_prefix = format!("{}.", manifest.component_id);
    let declared = manifest
        .instance_rules
        .status_summary
        .fields
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let expected = declared
        .iter()
        .copied()
        .filter(|field| !reserved_projection_field(field))
        .collect::<BTreeSet<_>>();
    let mut actual = BTreeSet::new();
    for field in safe_fields {
        let Some(suffix) = field.key.strip_prefix(&component_prefix) else {
            return Err(ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::SafeFieldNamespaceInvalid,
            ));
        };
        if reserved_projection_field(suffix) {
            return Err(ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::ReservedSafeField,
            ));
        }
        if !declared.contains(suffix) {
            return Err(ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::SafeFieldNotDeclared,
            ));
        }
        if !actual.insert(suffix) {
            return Err(ComponentStatusProjectionError::new(
                ComponentStatusProjectionErrorKind::InvalidStatus,
            ));
        }
    }
    if actual != expected {
        return Err(ComponentStatusProjectionError::new(
            ComponentStatusProjectionErrorKind::SafeFieldMissing,
        ));
    }
    Ok(())
}

fn reserved_projection_field(field: &str) -> bool {
    COMPONENT_STATUS_TOP_LEVEL_PROJECTION_FIELDS.contains(&field)
        || COMPONENT_STATUS_DERIVED_PROJECTION_FIELDS.contains(&field)
}

fn safe_field_value(value: &InstanceSafeFieldValue) -> Value {
    match value {
        InstanceSafeFieldValue::String(value) => Value::String(value.clone()),
        InstanceSafeFieldValue::Integer(value) => Value::from(*value),
        InstanceSafeFieldValue::Boolean(value) => Value::from(*value),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};
    use yichen_contracts::{
        INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceLifecycle, InstanceObjectRef,
        InstanceRuntimeRecord, InstanceStatusSnapshot,
    };

    use super::*;
    use crate::authoring::system_journal_author_manifest;

    fn journal_safe_fields() -> Vec<InstanceSafeField> {
        vec![
            InstanceSafeField {
                key: "yichen.journal.active_surface_id".to_owned(),
                value: InstanceSafeFieldValue::String("yichen.journal.surface.document".to_owned()),
            },
            InstanceSafeField {
                key: "yichen.journal.document_format".to_owned(),
                value: InstanceSafeFieldValue::String("docx".to_owned()),
            },
            InstanceSafeField {
                key: "yichen.journal.has_unsaved_changes".to_owned(),
                value: InstanceSafeFieldValue::Boolean(true),
            },
            InstanceSafeField {
                key: "yichen.journal.word_count".to_owned(),
                value: InstanceSafeFieldValue::Integer(42),
            },
        ]
    }

    fn journal_draft(safe_fields: Vec<InstanceSafeField>) -> InstanceStatusDraft {
        InstanceStatusDraft {
            title: Some("Journal".to_owned()),
            summary: Some("42 words".to_owned()),
            dirty: true,
            current_object_ref: Some(InstanceObjectRef {
                object_type: "journal.document".to_owned(),
                object_id: "instance-01".to_owned(),
                committed_revision: Some(7),
            }),
            selection_ref: None,
            safe_fields,
            available_commands: vec!["yichen.journal.content.inspect".to_owned()],
        }
    }

    fn journal_entry() -> InstanceRuntimeEntry {
        let draft = journal_draft(journal_safe_fields());
        InstanceRuntimeEntry {
            instance: InstanceRuntimeRecord {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                person_id: "person-01".to_owned(),
                workspace_id: "workspace-01".to_owned(),
                lifecycle: InstanceLifecycle::Active,
                revision: 2,
            },
            status: Some(InstanceStatusSnapshot {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: "instance-01".to_owned(),
                revision: 2,
                title: draft.title,
                summary: draft.summary,
                dirty: draft.dirty,
                current_object_ref: draft.current_object_ref,
                selection_ref: draft.selection_ref,
                safe_fields: draft.safe_fields,
                available_commands: draft.available_commands,
            }),
        }
    }

    #[test]
    fn journal_projection_matches_the_declared_schema_fields() {
        let manifest = system_journal_author_manifest();
        let normalized = normalize_author_component_status(&manifest, &journal_entry())
            .expect("normalized journal status");
        let projection = normalized.projection.expect("published projection");
        let projected_fields = projection.keys().cloned().collect::<BTreeSet<_>>();
        let schemas = crate::test_fixtures::journal_schema_values();
        let schema = schemas
            .get(&(
                manifest.component_id.clone(),
                manifest.instance_rules.status_summary.schema_ref.clone(),
            ))
            .expect("journal status schema");
        let schema_fields = schema["properties"]
            .as_object()
            .expect("schema properties")
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();

        assert_eq!(projected_fields, schema_fields);
        assert_eq!(normalized.schema_version, 1);
        assert_eq!(projection["selection_reference"], Value::Null);
        assert_eq!(projection["draft_presence"], true);
        assert_eq!(projection["has_unsaved_changes"], true);
        assert_eq!(projection["word_count"], 42);
    }

    #[test]
    fn author_status_rejects_reserved_and_missing_component_fields() {
        let manifest = system_journal_author_manifest();
        let mut reserved = journal_safe_fields();
        reserved[2] = InstanceSafeField {
            key: "yichen.journal.draft_presence".to_owned(),
            value: InstanceSafeFieldValue::Boolean(true),
        };
        assert_eq!(
            validate_author_component_status(&manifest, &journal_draft(reserved))
                .expect_err("derived fields cannot be published")
                .kind(),
            ComponentStatusProjectionErrorKind::ReservedSafeField
        );

        let mut missing = journal_safe_fields();
        missing.pop();
        assert_eq!(
            validate_author_component_status(&manifest, &journal_draft(missing))
                .expect_err("all component-owned fields are required")
                .kind(),
            ComponentStatusProjectionErrorKind::SafeFieldMissing
        );
    }

    #[test]
    fn every_status_schema_requires_exact_fields_and_supported_keywords() {
        let manifest = system_journal_author_manifest();
        let schemas = crate::test_fixtures::journal_schema_values();
        let schema = schemas
            .get(&(
                manifest.component_id.clone(),
                manifest.instance_rules.status_summary.schema_ref.clone(),
            ))
            .expect("journal status schema");
        validate_author_status_schema(&manifest, schema).expect("strict aligned schema");

        let mut missing_required = schema.clone();
        missing_required["required"]
            .as_array_mut()
            .expect("required")
            .pop();
        assert_eq!(
            validate_author_status_schema(&manifest, &missing_required)
                .expect_err("required must exactly match manifest fields")
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaInvalid
        );

        let mut unsupported = schema.clone();
        unsupported["properties"]["title"]["pattern"] = json!(".*");
        assert_eq!(
            validate_author_status_schema(&manifest, &unsupported)
                .expect_err("unsupported keywords fail closed")
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaInvalid
        );
    }

    #[test]
    fn status_publish_executes_const_enum_and_length_constraints() {
        let manifest = system_journal_author_manifest();

        let mut wrong_const = journal_draft(journal_safe_fields());
        wrong_const.safe_fields[0].value =
            InstanceSafeFieldValue::String("yichen.journal.surface.other".to_owned());
        assert_eq!(
            validate_author_component_status(&manifest, &wrong_const)
                .expect_err("const mismatch")
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaMismatch
        );

        let mut wrong_enum = journal_draft(journal_safe_fields());
        wrong_enum.safe_fields[1].value = InstanceSafeFieldValue::String("odt".to_owned());
        assert_eq!(
            validate_author_component_status(&manifest, &wrong_enum)
                .expect_err("enum mismatch")
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaMismatch
        );

        let mut too_long = journal_draft(journal_safe_fields());
        too_long.title = Some("a".repeat(121));
        assert_eq!(
            validate_author_component_status(&manifest, &too_long)
                .expect_err("schema maxLength")
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaMismatch
        );
    }

    #[test]
    fn explicit_status_schema_preserves_embedded_checks_and_rejects_wrong_schema() {
        let manifest = system_journal_author_manifest();
        let schemas = crate::test_fixtures::journal_schema_values();
        let schema = &schemas[&(
            manifest.component_id.clone(),
            manifest.instance_rules.status_summary.schema_ref.clone(),
        )];
        let valid = journal_draft(journal_safe_fields());
        assert_eq!(
            validate_author_component_status(&manifest, &valid),
            validate_author_component_status_with_schema(&manifest, &valid, schema)
        );

        let mut missing = journal_safe_fields();
        missing.pop();
        let missing = journal_draft(missing);
        assert_eq!(
            validate_author_component_status(&manifest, &missing),
            validate_author_component_status_with_schema(&manifest, &missing, schema)
        );

        assert_eq!(
            validate_author_component_status_with_schema(&manifest, &valid, &json!({}))
                .unwrap_err()
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaInvalid
        );
        let mut wrong_owner = schema.clone();
        wrong_owner["properties"]["active_surface_id"]["const"] =
            json!("other.component.surface.document");
        assert_eq!(
            validate_author_component_status_with_schema(&manifest, &valid, &wrong_owner)
                .unwrap_err()
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaMismatch
        );
        let mut missing_field = schema.clone();
        missing_field["properties"]
            .as_object_mut()
            .unwrap()
            .remove("title");
        assert_eq!(
            validate_author_component_status_with_schema(&manifest, &valid, &missing_field)
                .unwrap_err()
                .kind(),
            ComponentStatusProjectionErrorKind::StatusSchemaInvalid
        );
    }
}
