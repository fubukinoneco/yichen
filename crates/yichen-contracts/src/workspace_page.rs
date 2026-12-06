use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ComponentServiceMode, ContractValidationError, WorkspaceEntryKind};

pub const WORKSPACE_PAGE_SCHEMA_VERSION: u16 = 1;
pub const WORKSPACE_LOCAL_FILES_METADATA_CAPABILITY: &str = "local_files.metadata.read.v5";
pub const WORKSPACE_PAGE_MAX_FIXED_MODULES: usize = 32;
pub const WORKSPACE_PAGE_MAX_COMPONENTS: usize = 128;
pub const WORKSPACE_PAGE_MAX_CHANNELS: usize = 128;
pub const WORKSPACE_PAGE_MAX_MISSING_COMPONENTS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspacePageRequest {
    pub workspace_id: String,
}

impl WorkspacePageRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspacePageAvailability {
    Available,
    Missing,
    Incompatible,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceFixedModuleKind {
    Profile,
    Workspaces,
    ResourceManager,
    JobCenter,
    LlmJobStatus,
    DownloadCenter,
    ComponentCatalog,
    AiFloating,
    Settings,
    Conversation,
    BeichenChat,
    Forum,
    Repository,
    Browser,
    PixelRoom,
    LocalFiles,
    Planning,
    Notebook,
    Multimedia,
}

impl<'de> Deserialize<'de> for WorkspaceFixedModuleKind {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "profile" => Ok(Self::Profile),
            "workspaces" => Ok(Self::Workspaces),
            "resource_manager" | "resource_explorer" | "knowledge_tables" => {
                Ok(Self::ResourceManager)
            }
            "job_center" => Ok(Self::JobCenter),
            "llm_job_status" => Ok(Self::LlmJobStatus),
            "download_center" => Ok(Self::DownloadCenter),
            "component_catalog" => Ok(Self::ComponentCatalog),
            "ai_floating" => Ok(Self::AiFloating),
            "settings" => Ok(Self::Settings),
            "conversation" => Ok(Self::Conversation),
            "beichen_chat" => Ok(Self::BeichenChat),
            "forum" => Ok(Self::Forum),
            "repository" => Ok(Self::Repository),
            "browser" => Ok(Self::Browser),
            "pixel_room" => Ok(Self::PixelRoom),
            "local_files" => Ok(Self::LocalFiles),
            "planning" => Ok(Self::Planning),
            "notebook" => Ok(Self::Notebook),
            "multimedia" => Ok(Self::Multimedia),
            _ => Err(serde::de::Error::unknown_variant(
                &value,
                &[
                    "profile",
                    "workspaces",
                    "resource_manager",
                    "job_center",
                    "llm_job_status",
                    "download_center",
                    "component_catalog",
                    "ai_floating",
                    "settings",
                    "conversation",
                    "beichen_chat",
                    "forum",
                    "repository",
                    "browser",
                    "pixel_room",
                    "local_files",
                    "planning",
                    "notebook",
                    "multimedia",
                ],
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceModuleServiceMode {
    LocalOnly,
    WorkspaceService,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceFixedModuleDeclaration {
    pub module_id: String,
    pub display_name: String,
    pub kind: WorkspaceFixedModuleKind,
    pub availability: WorkspacePageAvailability,
    /// Source-side export policy. `None` is treated as local-only for legacy
    /// declarations; remote adapters may only publish explicit opt-ins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_mode: Option<WorkspaceModuleServiceMode>,
}

impl WorkspaceFixedModuleDeclaration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("module_id", &self.module_id)?;
        validate_visible("display_name", &self.display_name, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceComponentSlot {
    pub component_id: String,
    pub required_version: String,
    pub display_name: String,
    pub default_view_id: String,
    pub availability: WorkspacePageAvailability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_mode: Option<ComponentServiceMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceChannelDeclaration {
    pub channel_id: String,
    pub display_name: String,
    pub availability: WorkspacePageAvailability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_mode: Option<WorkspaceModuleServiceMode>,
}

impl WorkspaceChannelDeclaration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("channel_id", &self.channel_id)?;
        validate_visible("display_name", &self.display_name, 128)
    }
}

impl WorkspaceComponentSlot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("component_id", &self.component_id)?;
        validate_identifier("required_version", &self.required_version)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_namespace("default_view_id", &self.default_view_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspaceMissingComponent {
    pub component_id: String,
    pub required_version: String,
    pub reason: String,
}

impl WorkspaceMissingComponent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("component_id", &self.component_id)?;
        validate_identifier("required_version", &self.required_version)?;
        validate_visible("reason", &self.reason, 256)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct WorkspacePageDeclaration {
    pub schema_version: u16,
    pub workspace_id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_description: Option<String>,
    pub kind: WorkspaceEntryKind,
    pub fixed_modules: Vec<WorkspaceFixedModuleDeclaration>,
    pub components: Vec<WorkspaceComponentSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<WorkspaceChannelDeclaration>,
    pub missing_components: Vec<WorkspaceMissingComponent>,
}

impl WorkspacePageDeclaration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != WORKSPACE_PAGE_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        if let Some(description) = &self.public_description {
            validate_visible("public_description", description, 512)?;
        }
        validate_bounded(
            "fixed_modules",
            self.fixed_modules.len(),
            WORKSPACE_PAGE_MAX_FIXED_MODULES,
        )?;
        validate_bounded(
            "components",
            self.components.len(),
            WORKSPACE_PAGE_MAX_COMPONENTS,
        )?;
        validate_bounded("channels", self.channels.len(), WORKSPACE_PAGE_MAX_CHANNELS)?;
        validate_bounded(
            "missing_components",
            self.missing_components.len(),
            WORKSPACE_PAGE_MAX_MISSING_COMPONENTS,
        )?;
        let mut module_ids = BTreeSet::new();
        for module in &self.fixed_modules {
            module.validate()?;
            if matches!(
                module.kind,
                WorkspaceFixedModuleKind::Profile
                    | WorkspaceFixedModuleKind::Workspaces
                    | WorkspaceFixedModuleKind::Settings
            ) {
                return Err(ContractValidationError::new(
                    "fixed_modules",
                    "identity, workspace selection, and local settings are outside workspace content",
                ));
            }
            if !module_ids.insert(&module.module_id) {
                return Err(ContractValidationError::new(
                    "fixed_modules",
                    "must contain unique module identifiers",
                ));
            }
            if self.kind != WorkspaceEntryKind::LocalPersonal
                && module.service_mode != Some(WorkspaceModuleServiceMode::WorkspaceService)
            {
                return Err(ContractValidationError::new(
                    "fixed_modules.service_mode",
                    "remote workspace modules must be explicitly exported by their source",
                ));
            }
        }
        let mut component_ids = BTreeSet::new();
        for component in &self.components {
            component.validate()?;
            if !component_ids.insert(&component.component_id) {
                return Err(ContractValidationError::new(
                    "components",
                    "must contain unique component identifiers",
                ));
            }
            if self.kind != WorkspaceEntryKind::LocalPersonal
                && component.service_mode != Some(ComponentServiceMode::WorkspaceService)
            {
                return Err(ContractValidationError::new(
                    "components.service_mode",
                    "remote workspace components must be explicitly exported by their source",
                ));
            }
        }
        let mut channel_ids = BTreeSet::new();
        for channel in &self.channels {
            channel.validate()?;
            if !channel_ids.insert(&channel.channel_id) {
                return Err(ContractValidationError::new(
                    "channels",
                    "must contain unique channel identifiers",
                ));
            }
            if self.kind != WorkspaceEntryKind::LocalPersonal
                && channel.service_mode != Some(WorkspaceModuleServiceMode::WorkspaceService)
            {
                return Err(ContractValidationError::new(
                    "channels.service_mode",
                    "remote workspace channels must be explicitly exported by their source",
                ));
            }
        }
        let mut missing_ids = BTreeSet::new();
        for missing in &self.missing_components {
            missing.validate()?;
            if !missing_ids.insert(&missing.component_id) {
                return Err(ContractValidationError::new(
                    "missing_components",
                    "must contain unique component identifiers",
                ));
            }
            if component_ids.contains(&missing.component_id) {
                return Err(ContractValidationError::new(
                    "missing_components",
                    "must not duplicate declared component slots",
                ));
            }
        }
        Ok(())
    }
}

fn validate_bounded(
    field: &'static str,
    len: usize,
    max: usize,
) -> Result<(), ContractValidationError> {
    if len > max {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded list",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notebook_kind_round_trips_through_the_manual_deserializer() {
        let encoded = serde_json::to_string(&WorkspaceFixedModuleKind::Notebook).expect("serialize");
        assert_eq!(encoded, "\"notebook\"");
        assert_eq!(
            serde_json::from_str::<WorkspaceFixedModuleKind>(&encoded).expect("deserialize"),
            WorkspaceFixedModuleKind::Notebook
        );
        assert!(serde_json::from_str::<WorkspaceFixedModuleKind>("\"notebook.component\"").is_err());
    }

    #[test]
    fn page_declaration_is_id_only_and_marks_missing_components() {
        let page = WorkspacePageDeclaration {
            public_description: None,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "workspace01".to_owned(),
            display_name: "本机个人工作区".to_owned(),
            kind: WorkspaceEntryKind::LocalPersonal,
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: "system.repository".to_owned(),
                display_name: "模组商店".to_owned(),
                kind: WorkspaceFixedModuleKind::Repository,
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(WorkspaceModuleServiceMode::LocalOnly),
            }],
            components: vec![WorkspaceComponentSlot {
                component_id: "yichen.journal".to_owned(),
                required_version: "0.1.0".to_owned(),
                display_name: "Journal".to_owned(),
                default_view_id: "yichen.journal.view.document.window".to_owned(),
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(ComponentServiceMode::LocalOnly),
            }],
            channels: Vec::new(),
            missing_components: vec![WorkspaceMissingComponent {
                component_id: "server.forum_widget".to_owned(),
                required_version: "0.1.0".to_owned(),
                reason: "server component is not installed locally".to_owned(),
            }],
        };
        page.validate().expect("valid page declaration");
        let encoded = serde_json::to_string(&page).expect("json");
        for forbidden in ["script", "source_url", "entrypoint", "code", "render"] {
            assert!(!encoded.contains(forbidden));
        }
    }

    #[test]
    fn workspace_pages_cannot_project_local_global_settings_or_identity_navigation() {
        for (module_id, kind) in [
            ("system.profile", WorkspaceFixedModuleKind::Profile),
            ("system.workspaces", WorkspaceFixedModuleKind::Workspaces),
            ("system.settings", WorkspaceFixedModuleKind::Settings),
        ] {
            let page = WorkspacePageDeclaration {
                public_description: None,
                schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
                workspace_id: "remote.workspace".to_owned(),
                display_name: "Remote workspace".to_owned(),
                kind: WorkspaceEntryKind::Server,
                fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                    module_id: module_id.to_owned(),
                    display_name: "Not workspace content".to_owned(),
                    kind,
                    availability: WorkspacePageAvailability::Available,
                    service_mode: Some(WorkspaceModuleServiceMode::WorkspaceService),
                }],
                components: Vec::new(),
                channels: Vec::new(),
                missing_components: Vec::new(),
            };
            assert!(page.validate().is_err());
        }
    }

    #[test]
    fn remote_components_require_explicit_source_service_export() {
        let mut page = WorkspacePageDeclaration {
            public_description: None,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "remote.workspace".to_owned(),
            display_name: "Remote workspace".to_owned(),
            kind: WorkspaceEntryKind::Server,
            fixed_modules: Vec::new(),
            components: vec![WorkspaceComponentSlot {
                component_id: "shared.notes".to_owned(),
                required_version: "0.1.0".to_owned(),
                display_name: "Shared notes".to_owned(),
                default_view_id: "shared.notes.view.main".to_owned(),
                availability: WorkspacePageAvailability::Available,
                service_mode: Some(ComponentServiceMode::LocalOnly),
            }],
            channels: Vec::new(),
            missing_components: Vec::new(),
        };
        assert!(page.validate().is_err());
        page.components[0].service_mode = Some(ComponentServiceMode::WorkspaceService);
        page.validate().expect("explicitly exported component");
    }

    #[test]
    fn resource_manager_serializes_canonically_and_reads_legacy_kinds() {
        assert_eq!(
            serde_json::to_string(&WorkspaceFixedModuleKind::ResourceManager).expect("serialize"),
            "\"resource_manager\""
        );
        for legacy in ["resource_explorer", "knowledge_tables"] {
            assert_eq!(
                serde_json::from_str::<WorkspaceFixedModuleKind>(&format!("\"{legacy}\""))
                    .expect("legacy alias"),
                WorkspaceFixedModuleKind::ResourceManager
            );
        }
    }

    #[test]
    fn beichen_chat_has_a_distinct_workspace_module_kind() {
        assert_eq!(
            serde_json::to_string(&WorkspaceFixedModuleKind::BeichenChat).expect("serialize"),
            "\"beichen_chat\""
        );
        assert_eq!(
            serde_json::from_str::<WorkspaceFixedModuleKind>("\"beichen_chat\"")
                .expect("deserialize"),
            WorkspaceFixedModuleKind::BeichenChat
        );
    }

    #[test]
    fn local_files_projection_is_a_fixed_explicit_service_not_a_component() {
        assert_eq!(
            serde_json::to_string(&WorkspaceFixedModuleKind::LocalFiles).expect("serialize"),
            "\"local_files\""
        );
        assert_eq!(
            serde_json::from_str::<WorkspaceFixedModuleKind>("\"local_files\"")
                .expect("same-version deserialize"),
            WorkspaceFixedModuleKind::LocalFiles
        );
        assert!(
            serde_json::from_str::<WorkspaceFixedModuleKind>("\"future_unknown_kind\"").is_err()
        );
        let mut page = WorkspacePageDeclaration {
            public_description: None,
            schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: "remote.workspace".into(),
            display_name: "Source workspace".into(),
            kind: WorkspaceEntryKind::Server,
            fixed_modules: vec![WorkspaceFixedModuleDeclaration {
                module_id: "server.local_files".into(),
                display_name: "Files".into(),
                kind: WorkspaceFixedModuleKind::LocalFiles,
                availability: WorkspacePageAvailability::Blocked,
                service_mode: None,
            }],
            components: vec![],
            channels: vec![],
            missing_components: vec![],
        };
        assert!(
            page.validate().is_err(),
            "no implicit local-source fallback"
        );
        page.fixed_modules[0].service_mode = Some(WorkspaceModuleServiceMode::WorkspaceService);
        page.validate().expect("fixed file service projection");
        assert!(
            page.components.is_empty(),
            "no temporary-instance quota or component grant"
        );
    }
}
