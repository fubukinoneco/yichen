use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, RevisionedWritePrecondition, validate_optional_browser_url};

pub const DESKTOP_LAYOUT_CONTRACT_VERSION: u16 = 2;
pub const DESKTOP_LAYOUT_MAX_DESKTOPS: usize = 5;
pub const DESKTOP_LAYOUT_MAX_WINDOWS: usize = 128;
pub const DESKTOP_LAYOUT_MIN_UI_SCALE: f64 = 0.75;
pub const DESKTOP_LAYOUT_MAX_UI_SCALE: f64 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DesktopLayoutWindowKind {
    WorkspaceSummary,
    ComponentView,
    Browser,
    AiConversation,
    ServerForum,
    FixedModule,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DesktopLayoutWindowPresentation {
    Desktop,
    Minimized,
    Closed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DesktopLayoutStrategy {
    #[default]
    Overlap,
    Magnetic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DesktopLayoutModulePresentation {
    Read,
    Quick,
    Full,
    Page,
    Compact,
    Audio,
    Study,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopLayoutModuleBinding {
    Library,
    Document { document_id: String },
    Source { source_id: String },
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutModuleInstance {
    pub instance_id: String,
    pub binding: DesktopLayoutModuleBinding,
    pub presentation: DesktopLayoutModulePresentation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutWindow {
    pub window_id: String,
    pub kind: DesktopLayoutWindowKind,
    pub target_id: String,
    pub component_id: Option<String>,
    pub view_id: Option<String>,
    pub style_profile_ref: Option<String>,
    pub browser_url: Option<String>,
    #[serde(default)]
    pub browser_label: Option<String>,
    /// Stable business binding only; never a session token or file capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub module_instance: Option<DesktopLayoutModuleInstance>,
    pub rect: DesktopLayoutRect,
    pub z_order: u16,
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<DesktopLayoutWindowPresentation>,
    /// Legacy v2 compatibility mirror. New writers also persist `presentation`.
    #[serde(default)]
    pub hidden: bool,
    #[serde(default = "default_window_locked")]
    pub locked: bool,
}

const fn default_window_locked() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutDesktop {
    pub desktop_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub layout_strategy: Option<DesktopLayoutStrategy>,
    /// Normal logical size; older snapshots use the workspace-level host window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub host_window: Option<DesktopLayoutHostWindow>,
    pub windows: Vec<DesktopLayoutWindow>,
    pub active_window_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutHostWindow {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutSnapshot {
    pub contract_version: u16,
    pub desktop_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub saved_at_unix_ms: Option<u64>,
    pub active_desktop_id: String,
    pub desktops: Vec<DesktopLayoutDesktop>,
    /// Compatibility fallback for desktops without their own saved size.
    pub host_window: DesktopLayoutHostWindow,
    pub ui_scale: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutLoadRequest {
    pub desktop_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutSaveRequest {
    pub precondition: RevisionedWritePrecondition,
    pub snapshot: DesktopLayoutSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum DesktopLayoutInstanceKind {
    Browser,
    ComponentView,
    ServerForum,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct DesktopLayoutInstanceProjectionRemoveRequest {
    pub desktop_id: String,
    pub instance_kind: DesktopLayoutInstanceKind,
    pub target_id: String,
}

impl DesktopLayoutLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("desktop_id", &self.desktop_id)
    }
}

impl DesktopLayoutSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.precondition.validate()?;
        self.snapshot.validate()?;
        if self.precondition.target_type != "desktop.layout"
            || self.precondition.target_id != self.snapshot.desktop_id
            || self.precondition.expected_revision != self.snapshot.revision
        {
            return Err(ContractValidationError::new(
                "precondition",
                "must bind the layout draft revision",
            ));
        }
        Ok(())
    }
}

impl DesktopLayoutInstanceProjectionRemoveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("desktop_id", &self.desktop_id)?;
        validate_identifier("target_id", &self.target_id)
    }
}

impl DesktopLayoutSnapshot {
    pub fn empty(desktop_id: String) -> Result<Self, ContractValidationError> {
        let snapshot = Self {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id,
            revision: 0,
            saved_at_unix_ms: None,
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![DesktopLayoutDesktop {
                desktop_id: "desktop.main".to_owned(),
                name: "默认桌面".to_owned(),
                layout_strategy: Some(DesktopLayoutStrategy::Overlap),
                host_window: None,
                windows: Vec::new(),
                active_window_id: None,
            }],
            host_window: DesktopLayoutHostWindow {
                width: 1280,
                height: 800,
            },
            ui_scale: 1.0,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != DESKTOP_LAYOUT_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_namespace("desktop_id", &self.desktop_id)?;
        if self.desktops.is_empty() || self.desktops.len() > DESKTOP_LAYOUT_MAX_DESKTOPS {
            return Err(ContractValidationError::new(
                "desktops",
                "must contain between one and five desktops",
            ));
        }
        let mut desktop_ids = BTreeSet::new();
        let mut module_bindings = BTreeMap::new();
        for desktop in &self.desktops {
            desktop.validate()?;
            for window in &desktop.windows {
                if let Some(instance) = window.module_instance.as_ref() {
                    let key = (window.target_id.as_str(), instance.instance_id.as_str());
                    if let Some(previous) = module_bindings.insert(key, &instance.binding) {
                        if previous != &instance.binding {
                            return Err(ContractValidationError::new(
                                "module_instance",
                                "must bind the same business object on every desktop",
                            ));
                        }
                    }
                }
            }
            if !desktop_ids.insert(desktop.desktop_id.as_str()) {
                return Err(ContractValidationError::new(
                    "desktops",
                    "must contain unique desktop IDs",
                ));
            }
        }
        if !desktop_ids.contains(self.active_desktop_id.as_str()) {
            return Err(ContractValidationError::new(
                "active_desktop_id",
                "must reference a saved desktop",
            ));
        }
        self.host_window.validate()?;
        if !self.ui_scale.is_finite()
            || !(DESKTOP_LAYOUT_MIN_UI_SCALE..=DESKTOP_LAYOUT_MAX_UI_SCALE).contains(&self.ui_scale)
        {
            return Err(ContractValidationError::new(
                "ui_scale",
                "must be between 0.75 and 1.5",
            ));
        }
        if self.revision == 0 && self.saved_at_unix_ms.is_some() {
            return Err(ContractValidationError::new(
                "saved_at_unix_ms",
                "cannot exist before the first save",
            ));
        }
        Ok(())
    }
}

impl DesktopLayoutDesktop {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("desktop_id", &self.desktop_id)?;
        validate_desktop_name(&self.name)?;
        if let Some(host_window) = &self.host_window {
            host_window.validate()?;
        }
        if self.windows.len() > DESKTOP_LAYOUT_MAX_WINDOWS {
            return Err(ContractValidationError::new(
                "windows",
                "exceeds the per-desktop window limit",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut z_orders = BTreeSet::new();
        let mut component_targets = BTreeSet::new();
        let mut browser_targets = BTreeSet::new();
        let mut forum_targets = BTreeSet::new();
        let mut fixed_module_targets = BTreeSet::new();
        let mut ai_conversation_target = None;
        for window in &self.windows {
            window.validate()?;
            if !ids.insert(window.window_id.as_str()) || !z_orders.insert(window.z_order) {
                return Err(ContractValidationError::new(
                    "windows",
                    "must contain unique window IDs and z-order values",
                ));
            }
            let target_is_unique = match window.kind {
                DesktopLayoutWindowKind::ComponentView => {
                    component_targets.insert(window.target_id.as_str())
                }
                DesktopLayoutWindowKind::Browser => {
                    browser_targets.insert(window.target_id.as_str())
                }
                DesktopLayoutWindowKind::AiConversation => ai_conversation_target
                    .replace(window.target_id.as_str())
                    .is_none(),
                DesktopLayoutWindowKind::ServerForum => {
                    forum_targets.insert(window.target_id.as_str())
                }
                DesktopLayoutWindowKind::FixedModule => {
                    // File-manager sessions are distinct windows, not singleton module views.
                    window.target_id == "system.local_file_manager"
                        || fixed_module_targets.insert((
                            window.target_id.as_str(),
                            window
                                .module_instance
                                .as_ref()
                                .map(|instance| instance.instance_id.as_str()),
                        ))
                }
                DesktopLayoutWindowKind::WorkspaceSummary => true,
            };
            if !target_is_unique {
                return Err(ContractValidationError::new(
                    "windows",
                    "must not repeat a component, browser, forum, single-window fixed module, or AI target within one desktop",
                ));
            }
        }
        if let Some(active) = self.active_window_id.as_ref() {
            let active_window = self
                .windows
                .iter()
                .find(|window| window.window_id == *active)
                .ok_or_else(|| {
                    ContractValidationError::new(
                        "active_window_id",
                        "must reference a saved window in the same desktop",
                    )
                })?;
            if active_window.resolved_presentation() != DesktopLayoutWindowPresentation::Desktop {
                return Err(ContractValidationError::new(
                    "active_window_id",
                    "must reference a desktop-presented window",
                ));
            }
        }
        Ok(())
    }
}

impl DesktopLayoutHostWindow {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if self.width < 960 || self.height < 640 || self.width > 16_384 || self.height > 16_384 {
            return Err(ContractValidationError::new(
                "host_window",
                "must be between 960x640 and 16384x16384",
            ));
        }
        Ok(())
    }
}

fn validate_desktop_name(value: &str) -> Result<(), ContractValidationError> {
    if value.trim() != value
        || value.is_empty()
        || value.chars().count() > 64
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "name",
            "must be a trimmed display name of at most 64 characters",
        ));
    }
    Ok(())
}

impl DesktopLayoutWindow {
    #[must_use]
    pub fn resolved_presentation(&self) -> DesktopLayoutWindowPresentation {
        self.presentation.unwrap_or(if self.hidden {
            DesktopLayoutWindowPresentation::Closed
        } else {
            DesktopLayoutWindowPresentation::Desktop
        })
    }

    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("window_id", &self.window_id)?;
        validate_identifier("target_id", &self.target_id)?;
        if let Some(instance) = self.module_instance.as_ref() {
            if self.kind != DesktopLayoutWindowKind::FixedModule
                || !matches!(
                    self.target_id.as_str(),
                    "system.notebook" | "system.multimedia"
                )
            {
                return Err(ContractValidationError::new(
                    "module_instance",
                    "is only supported by registered instance modules",
                ));
            }
            let supported_binding = match self.target_id.as_str() {
                "system.notebook" => {
                    !matches!(instance.binding, DesktopLayoutModuleBinding::Session)
                        && matches!(
                            instance.presentation,
                            DesktopLayoutModulePresentation::Read
                                | DesktopLayoutModulePresentation::Quick
                                | DesktopLayoutModulePresentation::Full
                        )
                }
                "system.multimedia" => {
                    matches!(instance.binding, DesktopLayoutModuleBinding::Session)
                        && matches!(
                            instance.presentation,
                            DesktopLayoutModulePresentation::Page
                                | DesktopLayoutModulePresentation::Compact
                                | DesktopLayoutModulePresentation::Audio
                                | DesktopLayoutModulePresentation::Study
                        )
                }
                _ => false,
            };
            if !supported_binding {
                return Err(ContractValidationError::new(
                    "module_instance",
                    "binding and presentation must belong to the target module",
                ));
            }
            validate_identifier("module_instance.instance_id", &instance.instance_id)?;
            if instance.instance_id.len() > 128
                || !instance.instance_id.bytes().all(|value| {
                    value.is_ascii_alphanumeric() || matches!(value, b'.' | b'_' | b':' | b'-')
                })
            {
                return Err(ContractValidationError::new(
                    "module_instance.instance_id",
                    "must be a stable instance identifier",
                ));
            }
            match &instance.binding {
                DesktopLayoutModuleBinding::Library | DesktopLayoutModuleBinding::Session => {}
                DesktopLayoutModuleBinding::Document { document_id } => {
                    validate_identifier("module_instance.document_id", document_id)?
                }
                DesktopLayoutModuleBinding::Source { source_id } => {
                    validate_identifier("module_instance.source_id", source_id)?
                }
            }
            let binding_id = match &instance.binding {
                DesktopLayoutModuleBinding::Library | DesktopLayoutModuleBinding::Session => None,
                DesktopLayoutModuleBinding::Document { document_id } => Some(document_id),
                DesktopLayoutModuleBinding::Source { source_id } => Some(source_id),
            };
            if binding_id.is_some_and(|value| {
                value.len() > 128
                    || !value.bytes().all(|value| {
                        value.is_ascii_alphanumeric() || matches!(value, b'.' | b'_' | b':' | b'-')
                    })
            }) {
                return Err(ContractValidationError::new(
                    "module_instance.binding",
                    "must contain only a stable business identifier",
                ));
            }
        } else if self.kind == DesktopLayoutWindowKind::FixedModule
            && matches!(
                self.target_id.as_str(),
                "system.notebook" | "system.multimedia"
            )
        {
            return Err(ContractValidationError::new(
                "module_instance",
                "is required for an instance module",
            ));
        }
        if self.z_order == 0
            || self.rect.width < 240
            || self.rect.height < 160
            || self.rect.width > 16_384
            || self.rect.height > 16_384
        {
            return Err(ContractValidationError::new(
                "window",
                "contains invalid Windows desktop geometry or z-order",
            ));
        }
        match self.kind {
            DesktopLayoutWindowKind::WorkspaceSummary
                if self.component_id.is_none()
                    && self.view_id.is_none()
                    && self.style_profile_ref.is_none()
                    && self.browser_url.is_none()
                    && self.browser_label.is_none() =>
            {
                Ok(())
            }
            DesktopLayoutWindowKind::ComponentView => {
                if self.browser_url.is_some() {
                    return Err(ContractValidationError::new(
                        "browser_url",
                        "must be empty for component windows",
                    ));
                }
                if self.browser_label.is_some() {
                    return Err(ContractValidationError::new(
                        "browser_label",
                        "must be empty for component windows",
                    ));
                }
                validate_namespace(
                    "component_id",
                    self.component_id.as_deref().ok_or_else(|| {
                        ContractValidationError::new("component_id", "is required")
                    })?,
                )?;
                validate_namespace(
                    "view_id",
                    self.view_id
                        .as_deref()
                        .ok_or_else(|| ContractValidationError::new("view_id", "is required"))?,
                )?;
                validate_namespace(
                    "style_profile_ref",
                    self.style_profile_ref.as_deref().ok_or_else(|| {
                        ContractValidationError::new("style_profile_ref", "is required")
                    })?,
                )
            }
            DesktopLayoutWindowKind::Browser
                if self.component_id.is_none()
                    && self.view_id.is_none()
                    && self.style_profile_ref.is_none() =>
            {
                validate_optional_browser_url("browser_url", self.browser_url.as_deref())?;
                validate_optional_window_label(self.browser_label.as_deref())
            }
            DesktopLayoutWindowKind::AiConversation
                if self.target_id == "system.ai-conversation"
                    && self.component_id.is_none()
                    && self.view_id.is_none()
                    && self.style_profile_ref.is_none()
                    && self.browser_url.is_none()
                    && self.browser_label.is_none() =>
            {
                Ok(())
            }
            DesktopLayoutWindowKind::ServerForum
                if self.component_id.is_none()
                    && self.view_id.is_none()
                    && self.style_profile_ref.is_none()
                    && self.browser_url.is_none()
                    && self.browser_label.is_none() =>
            {
                Ok(())
            }
            DesktopLayoutWindowKind::FixedModule
                if self.component_id.is_none()
                    && self.view_id.is_none()
                    && self.style_profile_ref.is_none()
                    && self.browser_url.is_none()
                    && self.browser_label.is_none() =>
            {
                validate_namespace("target_id", &self.target_id)
            }
            _ => Err(ContractValidationError::new(
                "window",
                "contains fields that do not match its kind",
            )),
        }
    }
}

fn validate_optional_window_label(value: Option<&str>) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.trim() != value
        || value.is_empty()
        || value.chars().count() > 96
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "browser_label",
            "must be a trimmed label of at most 96 characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notebook_window(window_id: &str, instance_id: &str, z_order: u16) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            kind: DesktopLayoutWindowKind::FixedModule,
            target_id: "system.notebook".to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            module_instance: Some(DesktopLayoutModuleInstance {
                instance_id: instance_id.to_owned(),
                binding: DesktopLayoutModuleBinding::Document {
                    document_id: "document-01".to_owned(),
                },
                presentation: DesktopLayoutModulePresentation::Quick,
            }),
            z_order,
            ..component_window(window_id, "system.notebook", false)
        }
    }

    #[test]
    fn notebook_layout_uses_stable_instances_without_component_fields_or_tokens() {
        let window = notebook_window("notebook-window-01", "notebook-01", 1);
        let mut snapshot = snapshot_with_desktop(window.clone());
        assert!(snapshot.validate().is_ok());
        let value = serde_json::to_value(&window).expect("serialize");
        assert_eq!(value["target_id"], "system.notebook");
        assert_eq!(value["module_instance"]["instance_id"], "notebook-01");
        assert_eq!(value["module_instance"]["presentation"], "quick");
        snapshot.desktops[0]
            .windows
            .push(notebook_window("notebook-window-02", "notebook-02", 2));
        assert!(snapshot.validate().is_ok());
        snapshot.desktops[0].windows[1].module_instance = window.module_instance.clone();
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn multimedia_layout_is_session_only_and_keeps_notebook_styles_separate() {
        let mut window = notebook_window("media-window-01", "media-01", 1);
        window.target_id = "system.multimedia".to_owned();
        window.module_instance = Some(DesktopLayoutModuleInstance {
            instance_id: "media-01".to_owned(),
            binding: DesktopLayoutModuleBinding::Session,
            presentation: DesktopLayoutModulePresentation::Audio,
        });
        assert!(window.validate().is_ok());
        let value = serde_json::to_value(&window).expect("serialize");
        assert_eq!(
            value["module_instance"]["binding"],
            serde_json::json!({"kind": "session"})
        );
        let instance = window.module_instance.as_mut().expect("instance");
        instance.presentation = DesktopLayoutModulePresentation::Read;
        assert!(window.validate().is_err());
        window
            .module_instance
            .as_mut()
            .expect("instance")
            .presentation = DesktopLayoutModulePresentation::Page;
        window.target_id = "system.notebook".to_owned();
        assert!(window.validate().is_err());
        window.target_id = "system.multimedia".to_owned();
        window.module_instance.as_mut().expect("instance").binding =
            DesktopLayoutModuleBinding::Source {
                source_id: "source-01".to_owned(),
            };
        assert!(window.validate().is_err());
        window.module_instance = None;
        assert!(window.validate().is_err());
    }

    #[test]
    fn notebook_instance_contract_does_not_loosen_legacy_windows() {
        let mut notebook = notebook_window("notebook-window-01", "notebook-01", 1);
        notebook.target_id = "system.pixel_room".to_owned();
        assert!(notebook.validate().is_err());
        notebook.target_id = "system.notebook".to_owned();
        notebook.module_instance = None;
        assert!(notebook.validate().is_err());
        notebook.module_instance = Some(DesktopLayoutModuleInstance {
            instance_id: "notebook-01".to_owned(),
            binding: DesktopLayoutModuleBinding::Library,
            presentation: DesktopLayoutModulePresentation::Full,
        });
        notebook.view_id = Some("invented.component.view".to_owned());
        assert!(notebook.validate().is_err());
        let mut value =
            serde_json::to_value(notebook_window("notebook-window-01", "notebook-01", 1))
                .expect("serialize");
        value["module_instance"]["binding"]["reference_id"] = "temporary-capability".into();
        assert!(serde_json::from_value::<DesktopLayoutWindow>(value).is_err());
    }

    #[test]
    fn notebook_projections_on_other_desktops_must_keep_the_same_business_binding() {
        let window = notebook_window("notebook-window-01", "notebook-01", 1);
        let mut snapshot = snapshot_with_desktop(window.clone());
        snapshot.desktops.push(DesktopLayoutDesktop {
            desktop_id: "desktop.second".to_owned(),
            name: "Second".to_owned(),
            layout_strategy: None,
            host_window: None,
            windows: vec![DesktopLayoutWindow {
                window_id: "notebook-window-02".to_owned(),
                ..window
            }],
            active_window_id: None,
        });
        assert!(snapshot.validate().is_ok());
        snapshot.desktops[1].windows[0]
            .module_instance
            .as_mut()
            .expect("instance")
            .binding = DesktopLayoutModuleBinding::Source {
            source_id: "other-source".to_owned(),
        };
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn layout_snapshot_stores_shared_references_without_business_content() {
        let window = component_window("window-01", "instance-01", false);
        let mut snapshot = snapshot_with_desktop(window.clone());
        snapshot.desktops.push(DesktopLayoutDesktop {
            desktop_id: "desktop.secondary".to_owned(),
            name: "Desktop 2".to_owned(),
            layout_strategy: Some(DesktopLayoutStrategy::Magnetic),
            host_window: None,
            windows: vec![DesktopLayoutWindow {
                window_id: "window-02".to_owned(),
                ..window
            }],
            active_window_id: Some("window-02".to_owned()),
        });
        assert!(snapshot.validate().is_ok());
        let value = serde_json::to_value(snapshot).expect("serialize");
        assert!(value.get("body").is_none());
        assert!(value.get("render_target").is_none());
        assert!(value.get("windows").is_none());
    }

    #[test]
    fn browser_layout_stores_only_last_url_and_window_geometry() {
        let snapshot = snapshot_with_desktop(DesktopLayoutWindow {
            window_id: "browser-window-01".to_owned(),
            kind: DesktopLayoutWindowKind::Browser,
            target_id: "browser-layout-01".to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: Some("https://example.com".to_owned()),
            browser_label: Some("示例".to_owned()),
            module_instance: None,
            rect: DesktopLayoutRect {
                x: 20,
                y: 20,
                width: 800,
                height: 560,
            },
            z_order: 1,
            maximized: false,
            presentation: None,
            hidden: false,
            locked: true,
        });
        snapshot.validate().expect("valid browser snapshot");
        let value = serde_json::to_value(snapshot).expect("serialize");
        assert!(value.get("history").is_none());
        assert!(value.get("cookie").is_none());
        assert!(value.get("download").is_none());
    }

    #[test]
    fn repeated_component_target_is_rejected_only_within_one_desktop() {
        let mut snapshot =
            snapshot_with_desktop(component_window("window-01", "instance-01", false));
        snapshot.desktops[0]
            .windows
            .push(component_window("window-02", "instance-01", false));
        snapshot.desktops[0].windows[1].z_order = 2;
        assert_eq!(
            snapshot.validate().expect_err("duplicate target").field(),
            "windows"
        );
    }

    #[test]
    fn distinct_component_instances_can_share_one_desktop() {
        let mut snapshot =
            snapshot_with_desktop(component_window("window-01", "instance-01", false));
        let mut second = component_window("window-02", "instance-02", false);
        second.z_order = 2;
        snapshot.desktops[0].windows.push(second);

        snapshot
            .validate()
            .expect("distinct component instances are valid on one desktop");
    }

    #[test]
    fn active_window_cannot_reference_hidden_window() {
        let snapshot = snapshot_with_desktop(component_window("window-01", "instance-01", true));
        assert_eq!(
            snapshot.validate().expect_err("hidden active").field(),
            "active_window_id"
        );
    }

    #[test]
    fn ai_conversation_is_a_single_system_window_per_desktop() {
        let mut snapshot = snapshot_with_desktop(ai_conversation_window("ai-window-01"));
        assert!(snapshot.validate().is_ok());

        let mut duplicate = ai_conversation_window("ai-window-02");
        duplicate.z_order = 2;
        snapshot.desktops[0].windows.push(duplicate);
        assert_eq!(
            snapshot
                .validate()
                .expect_err("duplicate AI window")
                .field(),
            "windows"
        );

        snapshot.desktops[0].windows.truncate(1);
        snapshot.desktops[0].windows[0].target_id = "system.other".to_owned();
        assert_eq!(
            snapshot.validate().expect_err("wrong AI target").field(),
            "window"
        );
    }

    #[test]
    fn forum_window_is_workspace_scoped_and_unique_per_desktop() {
        let forum = DesktopLayoutWindow {
            window_id: "forum-window-01".to_owned(),
            kind: DesktopLayoutWindowKind::ServerForum,
            target_id: "1".repeat(32),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: None,
            browser_label: None,
            module_instance: None,
            rect: DesktopLayoutRect {
                x: 20,
                y: 20,
                width: 760,
                height: 560,
            },
            z_order: 1,
            maximized: false,
            presentation: None,
            hidden: false,
            locked: true,
        };
        let mut snapshot = snapshot_with_desktop(forum.clone());
        snapshot.validate().expect("valid forum window");

        let mut duplicate = forum;
        duplicate.window_id = "forum-window-02".to_owned();
        duplicate.z_order = 2;
        snapshot.desktops[0].windows.push(duplicate);
        assert_eq!(
            snapshot
                .validate()
                .expect_err("duplicate workspace forum")
                .field(),
            "windows"
        );
    }

    #[test]
    fn fixed_module_window_uses_a_unique_module_namespace() {
        let fixed_module = DesktopLayoutWindow {
            window_id: "fixed-module-window-01".to_owned(),
            kind: DesktopLayoutWindowKind::FixedModule,
            target_id: "system.pixel_room".to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: None,
            browser_label: None,
            module_instance: None,
            rect: DesktopLayoutRect {
                x: 20,
                y: 20,
                width: 640,
                height: 440,
            },
            z_order: 1,
            maximized: false,
            presentation: None,
            hidden: false,
            locked: true,
        };
        let mut snapshot = snapshot_with_desktop(fixed_module.clone());
        snapshot.validate().expect("valid fixed module window");

        let mut duplicate = fixed_module.clone();
        duplicate.window_id = "fixed-module-window-02".to_owned();
        duplicate.z_order = 2;
        snapshot.desktops[0].windows.push(duplicate);
        assert_eq!(
            snapshot
                .validate()
                .expect_err("duplicate fixed module")
                .field(),
            "windows"
        );

        snapshot.desktops[0].windows.truncate(1);
        snapshot.desktops[0].windows[0].target_id = "pixel-room".to_owned();
        assert_eq!(
            snapshot
                .validate()
                .expect_err("fixed module target without namespace")
                .field(),
            "target_id"
        );

        snapshot.desktops[0].windows[0] = fixed_module;
        snapshot.desktops[0].windows[0].browser_url = Some("https://example.com".to_owned());
        assert_eq!(
            snapshot
                .validate()
                .expect_err("fixed module cannot carry browser state")
                .field(),
            "window"
        );
    }

    #[test]
    fn local_file_manager_windows_preserve_independent_records_after_close() {
        let mut snapshot = snapshot_with_desktop(file_manager_window("file-one", 1));
        let mut second = file_manager_window("file-two", 2);
        second.rect.x = 100;
        second.locked = false;
        let mut minimized = file_manager_window("file-three", 3);
        minimized.presentation = Some(DesktopLayoutWindowPresentation::Minimized);
        snapshot.desktops[0].windows.extend([second, minimized]);
        snapshot.desktops[0].active_window_id = Some("file-two".to_owned());
        snapshot
            .validate()
            .expect("independent canonical file-manager windows");
        snapshot.desktops[0].windows[0].presentation =
            Some(DesktopLayoutWindowPresentation::Closed);
        snapshot.desktops[0].windows[0].hidden = true;
        snapshot
            .validate()
            .expect("closed file record remains part of the valid layout");
        let reopened: DesktopLayoutSnapshot = serde_json::from_slice(
            &serde_json::to_vec(&snapshot).expect("serialize current layout"),
        )
        .expect("deserialize current layout");
        reopened
            .validate()
            .expect("validate saved multi-file layout");
        assert_eq!(reopened, snapshot);
        assert_eq!(reopened.desktops[0].windows.len(), 3);
        assert_eq!(
            reopened.desktops[0].windows[0].resolved_presentation(),
            DesktopLayoutWindowPresentation::Closed
        );
        assert_eq!(
            reopened.desktops[0].windows[2].resolved_presentation(),
            DesktopLayoutWindowPresentation::Minimized
        );
    }

    #[test]
    fn local_file_manager_exception_is_exact_and_preserves_window_constraints() {
        let mut valid = snapshot_with_desktop(file_manager_window("file-one", 1));
        valid.desktops[0]
            .windows
            .push(file_manager_window("file-two", 2));
        valid
            .validate()
            .expect("canonical file-manager multi-window layout");
        for singleton in [
            "system.pixel_room",
            "system.other_module",
            "system.local_file_manager_extra",
            "system.local_file_manager.view",
        ] {
            let mut snapshot = valid.clone();
            for window in &mut snapshot.desktops[0].windows {
                window.target_id = singleton.to_owned();
            }
            assert_eq!(
                snapshot
                    .validate()
                    .expect_err("other fixed modules remain unique")
                    .field(),
                "windows"
            );
            snapshot.desktops[0].windows[1].presentation =
                Some(DesktopLayoutWindowPresentation::Closed);
            snapshot.desktops[0].windows[1].hidden = true;
            assert_eq!(
                snapshot
                    .validate()
                    .expect_err("closed singleton records do not bypass uniqueness")
                    .field(),
                "windows"
            );
        }
        let mut duplicate_id = valid.clone();
        duplicate_id.desktops[0].windows[1].window_id = "file-one".to_owned();
        assert_eq!(
            duplicate_id
                .validate()
                .expect_err("file IDs remain unique")
                .field(),
            "windows"
        );
        let mut duplicate_order = valid.clone();
        duplicate_order.desktops[0].windows[1].z_order = 1;
        assert_eq!(
            duplicate_order
                .validate()
                .expect_err("file z-order remains unique")
                .field(),
            "windows"
        );
        let mut invalid_fields = valid.clone();
        invalid_fields.desktops[0].windows[1].component_id = Some("component.other".to_owned());
        assert_eq!(
            invalid_fields
                .validate()
                .expect_err("fixed-module fields remain constrained")
                .field(),
            "window"
        );
        let mut invalid_geometry = valid.clone();
        invalid_geometry.desktops[0].windows[1].rect.width = 239;
        assert_eq!(
            invalid_geometry
                .validate()
                .expect_err("file geometry remains bounded")
                .field(),
            "window"
        );
        valid.desktops[0].windows[0].presentation = Some(DesktopLayoutWindowPresentation::Closed);
        valid.desktops[0].windows[0].hidden = true;
        assert_eq!(
            valid
                .validate()
                .expect_err("closed file window cannot stay active")
                .field(),
            "active_window_id"
        );
    }

    #[test]
    fn local_file_manager_closed_records_still_count_toward_layout_window_limit() {
        let mut snapshot = snapshot_with_desktop(file_manager_window("file-one", 1));
        snapshot.desktops[0].active_window_id = None;
        snapshot.desktops[0].windows = (0..DESKTOP_LAYOUT_MAX_WINDOWS)
            .map(|index| {
                let mut window = file_manager_window(&format!("file-{index}"), (index + 1) as u16);
                window.presentation = Some(DesktopLayoutWindowPresentation::Closed);
                window.hidden = true;
                window
            })
            .collect();
        snapshot
            .validate()
            .expect("the unchanged exact layout limit is legal");
        snapshot.desktops[0]
            .windows
            .push(file_manager_window("file-over-limit", 129));
        assert_eq!(
            snapshot
                .validate()
                .expect_err("file sessions cannot bypass the layout cap")
                .field(),
            "windows"
        );
    }

    #[test]
    fn local_file_manager_layout_save_preserves_revision_precondition_binding() {
        let mut snapshot = snapshot_with_desktop(file_manager_window("file-one", 1));
        snapshot.desktops[0]
            .windows
            .push(file_manager_window("file-two", 2));
        snapshot.revision = 7;
        let request = DesktopLayoutSaveRequest {
            precondition: RevisionedWritePrecondition {
                target_type: "desktop.layout".to_owned(),
                target_id: snapshot.desktop_id.clone(),
                expected_revision: 7,
            },
            snapshot,
        };
        request
            .validate()
            .expect("current multi-file draft binds its revision");
        let mut wrong_revision = request.clone();
        wrong_revision.precondition.expected_revision = 6;
        assert_eq!(
            wrong_revision
                .validate()
                .expect_err("stale draft binding")
                .field(),
            "precondition"
        );
        let mut wrong_target = request.clone();
        wrong_target.precondition.target_id = "desktop.other".to_owned();
        assert_eq!(
            wrong_target
                .validate()
                .expect_err("other layout target")
                .field(),
            "precondition"
        );
        let mut wrong_type = request;
        wrong_type.precondition.target_type = "desktop.other".to_owned();
        assert_eq!(
            wrong_type
                .validate()
                .expect_err("other revisioned-write kind")
                .field(),
            "precondition"
        );
    }

    #[test]
    fn older_v2_window_records_default_to_locked_without_a_browser_label() {
        let value = serde_json::json!({
            "window_id": "window-legacy",
            "kind": "workspace_summary",
            "target_id": "workspace-01",
            "component_id": null,
            "view_id": null,
            "style_profile_ref": null,
            "browser_url": null,
            "rect": { "x": 0, "y": 0, "width": 640, "height": 480 },
            "z_order": 1,
            "maximized": false,
            "hidden": false
        });
        let window: DesktopLayoutWindow = serde_json::from_value(value).expect("older v2 record");
        assert!(window.locked);
        assert!(window.browser_label.is_none());
        assert_eq!(
            window.resolved_presentation(),
            DesktopLayoutWindowPresentation::Desktop
        );
    }

    #[test]
    fn older_v2_desktop_records_default_to_overlap_and_workspace_host_size() {
        let value = serde_json::json!({
            "desktop_id": "desktop.main",
            "name": "Desktop 1",
            "windows": [],
            "active_window_id": null
        });
        let desktop: DesktopLayoutDesktop =
            serde_json::from_value(value).expect("older v2 desktop");
        assert_eq!(desktop.layout_strategy, None);
        assert_eq!(desktop.host_window, None);
        let serialized = serde_json::to_value(desktop).expect("serialize older v2 desktop");
        assert!(serialized.get("host_window").is_none());
    }

    #[test]
    fn desktop_host_size_uses_the_same_bounds_as_the_workspace_fallback() {
        let mut snapshot = DesktopLayoutSnapshot::empty("desktop.personal".to_owned())
            .expect("empty desktop layout");
        for (width, height) in [(960, 640), (16_384, 16_384)] {
            snapshot.desktops[0].host_window = Some(DesktopLayoutHostWindow { width, height });
            assert!(snapshot.validate().is_ok());
        }
        for (width, height) in [(959, 640), (960, 639), (16_385, 640), (960, 16_385)] {
            snapshot.desktops[0].host_window = Some(DesktopLayoutHostWindow { width, height });
            assert_eq!(
                snapshot
                    .validate()
                    .expect_err("invalid desktop size")
                    .field(),
                "host_window"
            );
        }
    }

    #[test]
    fn legacy_hidden_migrates_to_closed_and_explicit_presentation_wins() {
        let mut legacy = component_window("window-legacy", "instance-legacy", true);
        assert_eq!(
            legacy.resolved_presentation(),
            DesktopLayoutWindowPresentation::Closed
        );

        legacy.presentation = Some(DesktopLayoutWindowPresentation::Minimized);
        assert_eq!(
            legacy.resolved_presentation(),
            DesktopLayoutWindowPresentation::Minimized
        );
        assert_eq!(
            serde_json::to_value(&legacy).expect("serialize")["presentation"],
            "minimized"
        );

        let snapshot = snapshot_with_desktop(legacy);
        assert_eq!(
            snapshot
                .validate()
                .expect_err("minimized active window")
                .field(),
            "active_window_id"
        );
    }

    #[test]
    fn instance_projection_removal_request_is_bounded_and_kind_explicit() {
        let request = DesktopLayoutInstanceProjectionRemoveRequest {
            desktop_id: "desktop.personal".to_owned(),
            instance_kind: DesktopLayoutInstanceKind::Browser,
            target_id: "browser-0000000000000001".to_owned(),
        };
        assert!(request.validate().is_ok());
        assert_eq!(
            serde_json::to_value(&request).expect("serialize")["instance_kind"],
            "browser"
        );
    }

    fn snapshot_with_desktop(window: DesktopLayoutWindow) -> DesktopLayoutSnapshot {
        let active_window_id = Some(window.window_id.clone());
        DesktopLayoutSnapshot {
            contract_version: DESKTOP_LAYOUT_CONTRACT_VERSION,
            desktop_id: "desktop.personal".to_owned(),
            revision: 1,
            saved_at_unix_ms: Some(1),
            active_desktop_id: "desktop.main".to_owned(),
            desktops: vec![DesktopLayoutDesktop {
                desktop_id: "desktop.main".to_owned(),
                name: "Desktop 1".to_owned(),
                layout_strategy: Some(DesktopLayoutStrategy::Overlap),
                host_window: None,
                windows: vec![window],
                active_window_id,
            }],
            host_window: DesktopLayoutHostWindow {
                width: 1280,
                height: 800,
            },
            ui_scale: 1.0,
        }
    }

    fn component_window(window_id: &str, target_id: &str, hidden: bool) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            window_id: window_id.to_owned(),
            kind: DesktopLayoutWindowKind::ComponentView,
            target_id: target_id.to_owned(),
            component_id: Some("yichen.journal".to_owned()),
            view_id: Some("yichen.journal.view.document.window".to_owned()),
            style_profile_ref: Some("style.component_default".to_owned()),
            browser_url: None,
            browser_label: None,
            module_instance: None,
            rect: DesktopLayoutRect {
                x: 10,
                y: 10,
                width: 640,
                height: 480,
            },
            z_order: 1,
            maximized: false,
            presentation: None,
            hidden,
            locked: true,
        }
    }

    fn ai_conversation_window(window_id: &str) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            window_id: window_id.to_owned(),
            kind: DesktopLayoutWindowKind::AiConversation,
            target_id: "system.ai-conversation".to_owned(),
            component_id: None,
            view_id: None,
            style_profile_ref: None,
            browser_url: None,
            browser_label: None,
            module_instance: None,
            rect: DesktopLayoutRect {
                x: 40,
                y: 40,
                width: 720,
                height: 560,
            },
            z_order: 1,
            maximized: false,
            presentation: None,
            hidden: false,
            locked: true,
        }
    }

    fn file_manager_window(window_id: &str, z_order: u16) -> DesktopLayoutWindow {
        DesktopLayoutWindow {
            kind: DesktopLayoutWindowKind::FixedModule,
            target_id: "system.local_file_manager".to_owned(),
            z_order,
            presentation: Some(DesktopLayoutWindowPresentation::Desktop),
            ..ai_conversation_window(window_id)
        }
    }
}
