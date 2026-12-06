use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

pub const ACTIVITY_CONTEXT_SCHEMA_VERSION: u16 = 1;
const MAX_CONTEXT_FIELDS: usize = 32;
const MAX_CAPABILITIES: usize = 32;
const MAX_AUTHORIZED_OBJECTS: usize = 16;
const MAX_FIELD_STRING_BYTES: usize = 1024;
const MAX_TITLE_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ActivitySurfaceKind {
    Desktop,
    SystemSurface,
    Window,
    FullPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ActivityContextFieldSource {
    System,
    Committed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum ActivityContextFieldValue {
    String(String),
    Integer(#[cfg_attr(feature = "typescript", ts(type = "number"))] i64),
    Boolean(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivitySurfaceRef {
    pub kind: ActivitySurfaceKind,
    pub surface_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityWorkspaceRef {
    pub workspace_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityComponentRef {
    pub component_id: String,
    pub instance_id: String,
    pub view_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityObjectRef {
    pub object_type: String,
    pub object_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub committed_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityContextField {
    pub key: String,
    pub value: ActivityContextFieldValue,
    pub source: ActivityContextFieldSource,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub committed_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityContextProjection {
    pub schema_version: u16,
    pub surface: ActivitySurfaceRef,
    pub workspace: Option<ActivityWorkspaceRef>,
    pub component: Option<ActivityComponentRef>,
    pub selection: Option<ActivityObjectRef>,
    pub available_capabilities: Vec<String>,
    pub fields: Vec<ActivityContextField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ActivityAuthorizationSource {
    ExplicitUser,
    ControlledTool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityAuthorizedObject {
    pub authorization_id: String,
    pub object: ActivityObjectRef,
    pub source: ActivityAuthorizationSource,
    pub allowed_fields: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub granted_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ActivityContextEnvelope {
    pub projection: ActivityContextProjection,
    pub authorized_objects: Vec<ActivityAuthorizedObject>,
}

impl ActivityContextEnvelope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.projection.validate()?;
        if self.authorized_objects.len() > MAX_AUTHORIZED_OBJECTS {
            return Err(ContractValidationError::new(
                "authorized_objects",
                "contains too many entries",
            ));
        }
        let mut authorization_ids = BTreeSet::new();
        for authorized in &self.authorized_objects {
            authorized.validate()?;
            if !authorization_ids.insert(authorized.authorization_id.as_str()) {
                return Err(ContractValidationError::new(
                    "authorization_id",
                    "must be unique",
                ));
            }
        }
        Ok(())
    }
}

impl ActivityContextProjection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != ACTIVITY_CONTEXT_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is unsupported",
            ));
        }
        self.surface.validate()?;
        if let Some(workspace) = &self.workspace {
            workspace.validate()?;
        }
        if let Some(component) = &self.component {
            component.validate()?;
        }
        if let Some(selection) = &self.selection {
            selection.validate()?;
        }
        validate_namespaces(
            "available_capabilities",
            &self.available_capabilities,
            MAX_CAPABILITIES,
        )?;
        if self.fields.len() > MAX_CONTEXT_FIELDS {
            return Err(ContractValidationError::new(
                "fields",
                "contains too many entries",
            ));
        }
        let mut keys = BTreeSet::new();
        for field in &self.fields {
            field.validate()?;
            if !keys.insert(field.key.as_str()) {
                return Err(ContractValidationError::new("key", "must be unique"));
            }
        }
        Ok(())
    }
}

impl ActivitySurfaceRef {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("surface_id", &self.surface_id)?;
        validate_text("title", &self.title, MAX_TITLE_BYTES)
    }
}

impl ActivityWorkspaceRef {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_text("display_name", &self.display_name, MAX_TITLE_BYTES)
    }
}

impl ActivityComponentRef {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("component_id", &self.component_id)?;
        validate_identifier("instance_id", &self.instance_id)?;
        validate_identifier("view_id", &self.view_id)
    }
}

impl ActivityObjectRef {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("object_type", &self.object_type)?;
        validate_identifier("object_id", &self.object_id)
    }
}

impl ActivityContextField {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_projection_field_key(&self.key)?;
        if let ActivityContextFieldValue::String(value) = &self.value {
            validate_text("value", value, MAX_FIELD_STRING_BYTES)?;
        }
        match (self.source, self.committed_revision) {
            (ActivityContextFieldSource::System, None)
            | (ActivityContextFieldSource::Committed, Some(_)) => Ok(()),
            (ActivityContextFieldSource::System, Some(_)) => Err(ContractValidationError::new(
                "committed_revision",
                "is invalid for system fields",
            )),
            (ActivityContextFieldSource::Committed, None) => Err(ContractValidationError::new(
                "committed_revision",
                "is required for committed fields",
            )),
        }
    }
}

fn validate_projection_field_key(value: &str) -> Result<(), ContractValidationError> {
    validate_namespace("key", value)?;
    let terminal = value.rsplit('.').next().unwrap_or_default();
    if matches!(
        terminal,
        "body" | "content" | "draft" | "raw" | "text" | "selection_text" | "raw_text"
    ) {
        return Err(ContractValidationError::new(
            "key",
            "is reserved for explicitly authorized content",
        ));
    }
    Ok(())
}

impl ActivityAuthorizedObject {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("authorization_id", &self.authorization_id)?;
        self.object.validate()?;
        validate_namespaces("allowed_fields", &self.allowed_fields, MAX_CONTEXT_FIELDS)?;
        if self.allowed_fields.is_empty() {
            return Err(ContractValidationError::new(
                "allowed_fields",
                "must not be empty",
            ));
        }
        if self.expires_at_unix_ms <= self.granted_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be after grant time",
            ));
        }
        Ok(())
    }
}

fn validate_namespaces(
    field: &'static str,
    values: &[String],
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if values.len() > maximum {
        return Err(ContractValidationError::new(
            field,
            "contains too many entries",
        ));
    }
    let mut unique = BTreeSet::new();
    for value in values {
        validate_namespace(field, value)?;
        if !unique.insert(value.as_str()) {
            return Err(ContractValidationError::new(field, "must be unique"));
        }
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() {
        return Err(ContractValidationError::new(field, "must not be empty"));
    }
    if value.len() > maximum_bytes {
        return Err(ContractValidationError::new(field, "is too long"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projection() -> ActivityContextProjection {
        ActivityContextProjection {
            schema_version: ACTIVITY_CONTEXT_SCHEMA_VERSION,
            surface: ActivitySurfaceRef {
                kind: ActivitySurfaceKind::Desktop,
                surface_id: "desktop:personal".to_owned(),
                title: "个人桌面".to_owned(),
            },
            workspace: None,
            component: None,
            selection: None,
            available_capabilities: vec!["workspace.read_summary".to_owned()],
            fields: vec![ActivityContextField {
                key: "workspace.mode".to_owned(),
                value: ActivityContextFieldValue::String("personal".to_owned()),
                source: ActivityContextFieldSource::System,
                committed_revision: None,
            }],
        }
    }

    #[test]
    fn base_projection_has_no_body_or_draft_slot() {
        let projection = projection();
        assert!(projection.validate().is_ok());
        let serialized = serde_json::to_value(&projection).expect("projection");
        assert!(serialized.get("body").is_none());
        assert!(serialized.get("draft").is_none());
        assert!(serialized.get("content").is_none());

        let mut unsafe_projection = projection.clone();
        unsafe_projection.fields[0].key = "journal.body".to_owned();
        assert!(unsafe_projection.validate().is_err());
    }

    #[test]
    fn committed_fields_require_their_backend_revision() {
        let mut projection = projection();
        projection.fields[0].source = ActivityContextFieldSource::Committed;
        assert!(projection.validate().is_err());
        projection.fields[0].committed_revision = Some(4);
        assert!(projection.validate().is_ok());
    }

    #[test]
    fn authorized_objects_are_limited_expiring_field_grants() {
        let object = ActivityAuthorizedObject {
            authorization_id: "grant-01".to_owned(),
            object: ActivityObjectRef {
                object_type: "journal.entry".to_owned(),
                object_id: "entry-01".to_owned(),
                committed_revision: Some(3),
            },
            source: ActivityAuthorizationSource::ExplicitUser,
            allowed_fields: vec!["journal.body".to_owned()],
            granted_at_unix_ms: 10,
            expires_at_unix_ms: 20,
        };
        let envelope = ActivityContextEnvelope {
            projection: projection(),
            authorized_objects: vec![object.clone()],
        };
        assert!(envelope.validate().is_ok());

        let invalid = ActivityContextEnvelope {
            projection: projection(),
            authorized_objects: vec![ActivityAuthorizedObject {
                allowed_fields: Vec::new(),
                ..object
            }],
        };
        assert!(invalid.validate().is_err());
    }
}
