use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::component::ComponentCatalogBinding;
use crate::job::JobRecord;
use crate::resource_control_plane::ResourceTaskProjection;
use crate::task::TaskProgress;
use crate::validation::{validate_identifier, validate_namespace};

pub const STANDARD_TASK_PROJECTION_VERSION: u16 = 1;
pub const STANDARD_TASK_MAX_TYPES: usize = 32;
pub const STANDARD_TASK_MAX_PAGE: u32 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum StandardTaskAction {
    Pause,
    Resume,
    Cancel,
}

/// A declaration selects an installed native adapter, never an executable command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskTypeDeclaration {
    pub type_id: String,
    pub type_version: u16,
    pub owner_adapter: String,
    pub display_name: String,
    #[serde(default)]
    pub actions: Vec<StandardTaskAction>,
}

impl StandardTaskTypeDeclaration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("type_id", &self.type_id)?;
        validate_namespace("owner_adapter", &self.owner_adapter)?;
        if self.type_version == 0 {
            return Err(ContractValidationError::new(
                "type_version",
                "must be positive",
            ));
        }
        text("display_name", &self.display_name, 128)?;
        if self.actions.len() != self.actions.iter().collect::<BTreeSet<_>>().len() {
            return Err(ContractValidationError::new("actions", "must be unique"));
        }
        Ok(())
    }
}

pub fn validate_standard_task_types(
    producer_id: &str,
    declarations: &[StandardTaskTypeDeclaration],
) -> Result<(), ContractValidationError> {
    if declarations.len() > STANDARD_TASK_MAX_TYPES {
        return Err(ContractValidationError::new(
            "task_types",
            "exceeds the declaration bound",
        ));
    }
    let mut ids = BTreeSet::new();
    for declaration in declarations {
        declaration.validate()?;
        if !declaration.type_id.starts_with(&format!("{producer_id}."))
            || !ids.insert(&declaration.type_id)
        {
            return Err(ContractValidationError::new(
                "task_types",
                "must be unique producer-owned types",
            ));
        }
    }
    Ok(())
}

/// Immutable admission evidence stored by the original task owner.
/// The catalog binding identifies its source, but is not a continuing grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskProducerBinding {
    pub schema_version: u16,
    pub provider_id: String,
    pub type_id: String,
    pub type_version: u16,
    pub owner_adapter: String,
    pub principal_id: String,
    pub workspace_id: String,
    pub source_id: String,
    pub component_id: String,
    pub component_version: String,
    pub instance_id: String,
    pub catalog: ComponentCatalogBinding,
}

impl StandardTaskProducerBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.schema_version)?;
        StandardTaskTypeDeclaration {
            type_id: self.type_id.clone(),
            type_version: self.type_version,
            owner_adapter: self.owner_adapter.clone(),
            display_name: "binding".to_owned(),
            actions: Vec::new(),
        }
        .validate()?;
        validate_namespace("provider_id", &self.provider_id)?;
        validate_namespace("component_id", &self.component_id)?;
        for (field, value) in [
            ("principal_id", &self.principal_id),
            ("workspace_id", &self.workspace_id),
            ("source_id", &self.source_id),
            ("instance_id", &self.instance_id),
        ] {
            validate_identifier(field, value)?;
        }
        text("component_version", &self.component_version, 64)?;
        if self.provider_id != self.component_id
            || !self.type_id.starts_with(&format!("{}.", self.component_id))
            || self.catalog.generation == 0
            || self.catalog.catalog_hash.len() != 64
            || !self
                .catalog
                .catalog_hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(ContractValidationError::new(
                "producer_binding",
                "has invalid producer or catalog evidence",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskReceiptProjection {
    pub receipt_ref: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum StandardTaskOwnerDetail {
    Resource { task: ResourceTaskProjection },
    Framework { job: JobRecord },
}

/// Original admitted-task attribution only; it grants no task or instance control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum StandardTaskPresentationProvenance {
    ServerMemberComponent {
        workspace_id: String,
        member_id: String,
        component_id: String,
        originating_instance_id: String,
    },
}

impl StandardTaskPresentationProvenance {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::ServerMemberComponent { workspace_id, member_id, component_id, originating_instance_id } => {
                validate_identifier("workspace_id", workspace_id)?;
                validate_namespace("component_id", component_id)?;
                validate_identifier("originating_instance_id", originating_instance_id)?;
                if workspace_id.chars().any(char::is_control)
                    || originating_instance_id.chars().any(char::is_control)
                    || member_id.len() != 32 || member_id == &"0".repeat(32)
                    || !member_id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(ContractValidationError::new("presentation_provenance", "has invalid member attribution"));
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskProjection {
    pub schema_version: u16,
    pub provider_id: String,
    pub type_id: String,
    pub type_version: u16,
    pub task_ref: String,
    /// A bounded original-owner query hint, never a task ID or authority.
    #[serde(default)]
    pub owner_locator: Option<String>,
    /// Opaque original-owner revision; timestamps are not replacement revisions.
    pub revision: String,
    pub workspace_id: String,
    pub title: String,
    /// Preserve original review, publishing, cancellation and admission states.
    pub state: String,
    pub phase: Option<String>,
    #[serde(default)]
    pub terminal: Option<bool>,
    pub progress: Option<TaskProgress>,
    pub available_actions: Vec<StandardTaskAction>,
    pub receipt: Option<StandardTaskReceiptProjection>,
    #[serde(default)]
    pub owner_detail: Option<StandardTaskOwnerDetail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub presentation_provenance: Option<StandardTaskPresentationProvenance>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub created_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub updated_at_unix_ms: Option<u64>,
}

impl StandardTaskProjection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.schema_version)?;
        validate_namespace("provider_id", &self.provider_id)?;
        validate_namespace("type_id", &self.type_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.type_version == 0
            || matches!((self.created_at_unix_ms, self.updated_at_unix_ms),
            (Some(created), Some(updated)) if updated < created)
        {
            return Err(ContractValidationError::new(
                "task",
                "has invalid version or time",
            ));
        }
        for (field, value, bound) in [
            ("task_ref", &self.task_ref, 512),
            ("revision", &self.revision, 256),
            ("title", &self.title, 256),
            ("state", &self.state, 128),
        ] {
            text(field, value, bound)?;
        }
        if let Some(phase) = &self.phase {
            text("phase", phase, 128)?;
        }
        validate_locator(self.owner_locator.as_deref())?;
        if let Some(progress) = &self.progress {
            progress.validate()?;
        }
        if let Some(provenance) = &self.presentation_provenance {
            provenance.validate()?;
        }
        if self.available_actions.len()
            != self.available_actions.iter().collect::<BTreeSet<_>>().len()
            || self.terminal == Some(true) && !self.available_actions.is_empty()
        {
            return Err(ContractValidationError::new(
                "available_actions",
                "invalid task actions",
            ));
        }
        if let Some(receipt) = &self.receipt {
            text("receipt_ref", &receipt.receipt_ref, 512)?;
            text("receipt_state", &receipt.state, 128)?;
        }
        let original_ref = match &self.owner_detail {
            Some(StandardTaskOwnerDetail::Resource { task }) => {
                task.validate()?;
                Some(&task.task_id)
            }
            Some(StandardTaskOwnerDetail::Framework { job }) => {
                job.validate()?;
                Some(&job.job_id)
            }
            None => None,
        };
        if original_ref.is_some_and(|original| original != &self.task_ref) {
            return Err(ContractValidationError::new(
                "owner_detail",
                "must keep the original task reference",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskListRequest {
    pub schema_version: u16,
    pub provider_id: Option<String>,
    pub type_id: Option<String>,
    pub limit: u32,
}

impl StandardTaskListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.schema_version)?;
        if !(1..=STANDARD_TASK_MAX_PAGE).contains(&self.limit) {
            return Err(ContractValidationError::new(
                "limit",
                "outside the task page bound",
            ));
        }
        if let Some(id) = &self.provider_id {
            validate_namespace("provider_id", id)?;
        }
        if let Some(id) = &self.type_id {
            validate_namespace("type_id", id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskReference {
    pub schema_version: u16,
    pub provider_id: String,
    pub type_id: String,
    pub task_ref: String,
    #[serde(default)]
    pub owner_locator: Option<String>,
}

impl StandardTaskReference {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        version(self.schema_version)?;
        validate_namespace("provider_id", &self.provider_id)?;
        validate_namespace("type_id", &self.type_id)?;
        text("task_ref", &self.task_ref, 512)?;
        validate_locator(self.owner_locator.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskControlRequest {
    pub reference: StandardTaskReference,
    pub expected_revision: String,
    pub caller_idempotency_key: String,
    pub action: StandardTaskAction,
}

impl StandardTaskControlRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.reference.validate()?;
        text("expected_revision", &self.expected_revision, 256)?;
        text("caller_idempotency_key", &self.caller_idempotency_key, 200)?;
        if !self
            .caller_idempotency_key
            .bytes()
            .all(|byte| (33..=126).contains(&byte))
        {
            return Err(ContractValidationError::new(
                "caller_idempotency_key",
                "must be visible ASCII",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskProviderReadStatus {
    pub provider_id: String,
    pub display_name: String,
    pub task_types: Vec<StandardTaskTypeDeclaration>,
    pub available: bool,
    pub has_more: bool,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct StandardTaskListResult {
    pub schema_version: u16,
    pub tasks: Vec<StandardTaskProjection>,
    pub providers: Vec<StandardTaskProviderReadStatus>,
}

fn version(value: u16) -> Result<(), ContractValidationError> {
    if value != STANDARD_TASK_PROJECTION_VERSION {
        return Err(ContractValidationError::new(
            "schema_version",
            "unsupported task projection version",
        ));
    }
    Ok(())
}

fn text(field: &'static str, value: &str, bound: usize) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > bound
        || value != value.trim()
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            field,
            "must be bounded visible text",
        ));
    }
    Ok(())
}

fn validate_locator(value: Option<&str>) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        text("owner_locator", value, 256)?;
        if !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        {
            return Err(ContractValidationError::new(
                "owner_locator",
                "must be a bounded opaque ASCII hint",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_declarations_are_bounded_passive_and_owned_by_the_declaring_producer() {
        let declaration = StandardTaskTypeDeclaration {
            type_id: "yichen.inspiration.generate".to_owned(),
            type_version: 1,
            owner_adapter: "workbench.component.v2".to_owned(),
            display_name: "Generate".to_owned(),
            actions: vec![StandardTaskAction::Cancel],
        };
        validate_standard_task_types("yichen.inspiration", &[declaration.clone()])
            .expect("declaration");
        assert!(validate_standard_task_types("yichen.other", &[declaration.clone()]).is_err());
        assert!(
            validate_standard_task_types(
                "yichen.inspiration",
                &[declaration.clone(), declaration.clone()]
            )
            .is_err()
        );
        let mut command = serde_json::to_value(declaration).expect("value");
        command["command"] = serde_json::json!("arbitrary.exec");
        assert!(serde_json::from_value::<StandardTaskTypeDeclaration>(command).is_err());
    }

    #[test]
    fn standard_task_projection_preserves_missing_owner_facts_and_bounded_locators() {
        let mut task = StandardTaskProjection {
            schema_version: 1,
            provider_id: "yichen.resource_manager".to_owned(),
            type_id: "yichen.resource_manager.stage1".to_owned(),
            type_version: 1,
            task_ref: "stage1-run:original".to_owned(),
            owner_locator: Some("resource:7".to_owned()),
            revision: "source:2:generation:3".to_owned(),
            workspace_id: "source-workspace".to_owned(),
            title: "Original resource task".to_owned(),
            state: "published".to_owned(),
            phase: None,
            terminal: None,
            progress: None,
            available_actions: vec![],
            receipt: None,
            owner_detail: None,
            presentation_provenance: None,
            created_at_unix_ms: None,
            updated_at_unix_ms: Some(10),
        };
        task.validate()
            .expect("no invented creation, terminal, receipt or action");
        let original = serde_json::to_value(&task).unwrap();
        assert!(original.get("presentation_provenance").is_none());
        assert_eq!(serde_json::from_value::<StandardTaskProjection>(original).unwrap(), task);
        for locator in ["file:///private/path", "resource:7\n", "", &"a".repeat(257)] {
            task.owner_locator = Some(locator.to_owned());
            assert!(task.validate().is_err());
        }
        task.owner_locator = None;
        task.created_at_unix_ms = Some(20);
        assert!(task.validate().is_err());
    }

    #[test]
    fn task_presentation_provenance_preserves_bounded_member_facts_without_control_claims() {
        let provenance = StandardTaskPresentationProvenance::ServerMemberComponent {
            workspace_id: "published-workspace".into(), member_id: "a".repeat(32),
            component_id: "yichen.entry_wordbook".into(), originating_instance_id: "original-instance".into(),
        };
        provenance.validate().unwrap();
        let mut encoded = serde_json::to_value(&provenance).unwrap();
        encoded["owner_person_id"] = serde_json::json!("claimed-owner");
        assert!(serde_json::from_value::<StandardTaskPresentationProvenance>(encoded).is_err());
        for member in ["0".repeat(32), "A".repeat(32), "a".repeat(64)] {
            let invalid = StandardTaskPresentationProvenance::ServerMemberComponent {
                workspace_id: "published-workspace".into(), member_id: member,
                component_id: "yichen.entry_wordbook".into(), originating_instance_id: "original-instance".into(),
            };
            assert!(invalid.validate().is_err());
        }
    }
}
