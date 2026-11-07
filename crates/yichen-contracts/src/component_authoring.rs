use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ContractValidationError;
use crate::component::{
    ComponentBackgroundPolicy, ComponentDependencyRequirement, ComponentInstancePolicy,
    ComponentInstanceScope, ComponentServiceMode, ComponentTrustLevel, ComponentViewGeometry,
    ComponentViewKind,
};
use crate::instance_runtime::{INSTANCE_STATUS_MAX_SAFE_FIELDS, InstanceLifecycle};
use crate::validation::{validate_identifier, validate_namespace};

pub const COMPONENT_AUTHOR_MANIFEST_VERSION: u16 = 2;
pub const COMPONENT_MAX_RENDER_TARGETS: usize = 16;
pub const COMPONENT_MAX_SURFACES: usize = 16;
pub const COMPONENT_MAX_VIEWPORT_STYLES: usize = 16;
pub const COMPONENT_MAX_CONTENT_TOOLS: usize = 32;
pub const COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES: u32 = 65_536;
pub const COMPONENT_STATUS_TOOL_WRAPPER_RESERVE_BYTES: u32 = 4_096;
pub const COMPONENT_MAX_STATUS_BYTES: u32 =
    COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES - COMPONENT_STATUS_TOOL_WRAPPER_RESERVE_BYTES;

/// Fields copied from `InstanceStatusDraft` into a normalized component status
/// projection. Author manifests list these unqualified names only when the
/// corresponding projection field is part of their status schema.
pub const COMPONENT_STATUS_TOP_LEVEL_PROJECTION_FIELDS: &[&str] = &[
    "available_commands",
    "current_object_reference",
    "dirty",
    "selection_reference",
    "summary",
    "title",
];

/// Host-derived fields that an author status schema may expose. They are not
/// component `safe_fields` and therefore never carry a component prefix in the
/// manifest field list.
pub const COMPONENT_STATUS_DERIVED_PROJECTION_FIELDS: &[&str] = &["draft_presence"];

/// Maximum number of fields in a normalized author status projection. Runtime
/// safe fields are bounded separately from the fixed host-owned projection
/// fields, so the public wrapper can expose one deterministic upper bound.
pub const COMPONENT_STATUS_MAX_PROJECTION_FIELDS: usize = INSTANCE_STATUS_MAX_SAFE_FIELDS
    + COMPONENT_STATUS_TOP_LEVEL_PROJECTION_FIELDS.len()
    + COMPONENT_STATUS_DERIVED_PROJECTION_FIELDS.len();

/// Stable host projection returned by `yichen.component_instances.status` for
/// manifest-authored components. The component content itself is deliberately
/// absent; `projection` contains only the manifest-declared status cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NormalizedAuthorComponentStatus {
    pub schema_version: u16,
    pub component_id: String,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub instance_revision: u64,
    pub lifecycle_state: InstanceLifecycle,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub status_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub projection: Option<BTreeMap<String, Value>>,
}

/// Canonical author-facing component contract. The three sections are kept
/// explicit so a component can be reviewed without reading runtime code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentAuthorManifest {
    pub manifest_version: u16,
    pub component_id: String,
    pub component_version: String,
    pub display_name: String,
    pub summary: String,
    pub icon_ref: String,
    pub provider_id: String,
    pub trust_level: ComponentTrustLevel,
    pub content: ComponentContentDefinition,
    pub instance_rules: ComponentInstanceRules,
    pub viewport_styles: ComponentViewportStylesDefinition,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_types: Vec<crate::standard_task::StandardTaskTypeDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentDefinition {
    pub manual_ref: String,
    /// Single package-owned CSS class that anchors every author stylesheet rule.
    pub style_scope: String,
    pub render_targets: Vec<ComponentAuthorRenderTarget>,
    pub surfaces: Vec<ComponentSurfaceDefinition>,
    pub tool_requirements: Vec<ComponentToolRequirement>,
    pub backend_capability_requirements: Vec<ComponentBackendCapabilityRequirement>,
    pub content_tools: Vec<ComponentContentToolDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_formats: Option<ComponentDocumentFormatsDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ComponentAuthorRenderTarget {
    HostBuiltin {
        render_target_id: String,
        renderer_id: String,
    },
    TrustedLocalBundle {
        render_target_id: String,
        bundle_id: String,
        export_id: String,
    },
    Declarative {
        render_target_id: String,
        schema_id: String,
    },
}

impl ComponentAuthorRenderTarget {
    #[must_use]
    pub fn render_target_id(&self) -> &str {
        match self {
            Self::HostBuiltin {
                render_target_id, ..
            }
            | Self::TrustedLocalBundle {
                render_target_id, ..
            }
            | Self::Declarative {
                render_target_id, ..
            } => render_target_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentSurfaceDefinition {
    pub surface_id: String,
    pub host_kinds: Vec<ComponentViewKind>,
    pub render_target_id: String,
    pub tool_feature_slices: Vec<String>,
    pub visible_fields: Vec<String>,
    pub submit_commands: Vec<String>,
    pub activity_projection: Vec<ComponentAuthorActivityProjectionField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentAuthorActivityProjectionField {
    ActiveSurface,
    CapabilitySummary,
    CommittedSummary,
    CommittedTitle,
    Component,
    DraftPresence,
    Instance,
    PageMode,
    SelectionReference,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentToolRequirement {
    pub package_id: String,
    pub version_requirement: String,
    pub requirement: ComponentDependencyRequirement,
    pub feature_slices: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_feature_slices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentBackendCapabilityRequirement {
    pub capability_id: String,
    pub version_requirement: String,
    pub requirement: ComponentDependencyRequirement,
    pub feature_slices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentContentToolMode {
    Read,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentConfirmationPolicy {
    NotRequired,
    BeforeExecution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentContentToolRuntimeKind {
    RichDocumentInspect,
    RichDocumentPatch,
    InstanceCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentToolDefinition {
    pub tool_id: String,
    pub version: String,
    pub mode: ComponentContentToolMode,
    pub runtime_kind: ComponentContentToolRuntimeKind,
    pub purpose: String,
    pub input_schema_ref: String,
    pub output_schema_ref: String,
    pub required_permissions: Vec<String>,
    pub confirmation_policy: ComponentConfirmationPolicy,
    pub requires_expected_revision: bool,
    pub max_result_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentDocumentFormatsDefinition {
    pub canonical_format: String,
    pub import: Vec<ComponentDocumentFormatDefinition>,
    pub export: Vec<ComponentDocumentFormatDefinition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentDocumentFidelity {
    Lossless,
    LosslessForPlainText,
    BestEffort,
    OptionalConverter,
    Lossy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentDocumentFormatDefinition {
    pub format_id: String,
    pub extensions: Vec<String>,
    pub fidelity: ComponentDocumentFidelity,
    pub degradation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceRules {
    pub scope: ComponentInstanceScope,
    pub cardinality: ComponentInstancePolicy,
    pub service_mode: ComponentServiceMode,
    pub temporary_identity_allowed: bool,
    pub instance_persistence: ComponentInstancePersistence,
    pub content_persistence: ComponentContentPersistence,
    pub unsaved_close_policy: ComponentUnsavedClosePolicy,
    pub background_policy: ComponentInstanceBackgroundPolicy,
    pub status_summary: ComponentStatusSummaryDefinition,
    pub resource_budget: ComponentResourceBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInstancePersistence {
    None,
    Metadata,
    Durable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentContentPersistence {
    BusinessStore,
    MemoryUntilExport,
    FileReferenceOnly,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentUnsavedClosePolicy {
    Discard,
    Confirm,
    BusinessOwned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInstanceBackgroundPolicy {
    Stop,
    SuspendWhenUnprojected,
    JobOwned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentStatusSummaryDefinition {
    pub schema_version: u16,
    pub schema_ref: String,
    pub max_bytes: u32,
    pub update_debounce_ms: u16,
    /// Unqualified names in the normalized status projection. Standard
    /// top-level/derived fields may be listed directly. Every component-owned
    /// `safe_fields` key must be `<component_id>.<field>`, where the stripped
    /// `<field>` suffix is declared here.
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInitializationPolicy {
    Lazy,
    Eager,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentMediaPolicy {
    StopWhenUnmounted,
    SuspendWhenUnmounted,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentResourceBudget {
    pub initialization: ComponentInitializationPolicy,
    pub max_background_tasks: u16,
    pub media_policy: ComponentMediaPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewportStylesDefinition {
    pub default_style_id: String,
    pub surface_defaults: Vec<ComponentSurfaceStyleDefault>,
    pub profiles: Vec<ComponentViewportStyleDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentSurfaceStyleDefault {
    pub surface_id: String,
    pub host_kind: ComponentViewKind,
    pub style_profile_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInformationDensity {
    Compact,
    Comfortable,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewportStyleDefinition {
    pub style_profile_id: String,
    pub display_name: String,
    pub purpose: String,
    pub target_surface_id: String,
    pub host_kinds: Vec<ComponentViewKind>,
    pub information_fields: Vec<String>,
    pub geometry: ComponentViewGeometry,
    pub information_density: ComponentInformationDensity,
    pub background_policy: ComponentBackgroundPolicy,
    pub effect_ids: Vec<String>,
}

impl ComponentAuthorManifest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.manifest_version != COMPONENT_AUTHOR_MANIFEST_VERSION {
            return Err(ContractValidationError::new(
                "manifest_version",
                "is unsupported",
            ));
        }
        validate_namespace("component_id", &self.component_id)?;
        validate_text("component_version", &self.component_version, 32)?;
        validate_text("display_name", &self.display_name, 128)?;
        validate_text("summary", &self.summary, 512)?;
        validate_namespace("icon_ref", &self.icon_ref)?;
        validate_namespace("provider_id", &self.provider_id)?;
        crate::standard_task::validate_standard_task_types(&self.component_id, &self.task_types)?;
        self.content
            .validate(&self.component_id, self.trust_level)?;
        self.instance_rules.validate()?;
        self.viewport_styles.validate(&self.content.surfaces)?;
        Ok(())
    }
}

impl ComponentContentDefinition {
    fn validate(
        &self,
        component_id: &str,
        trust_level: ComponentTrustLevel,
    ) -> Result<(), ContractValidationError> {
        validate_namespace("manual_ref", &self.manual_ref)?;
        validate_style_scope(&self.style_scope)?;
        if self.render_targets.is_empty()
            || self.render_targets.len() > COMPONENT_MAX_RENDER_TARGETS
            || self.surfaces.is_empty()
            || self.surfaces.len() > COMPONENT_MAX_SURFACES
        {
            return Err(ContractValidationError::new(
                "content",
                "must declare bounded render targets and surfaces",
            ));
        }
        let mut render_targets = BTreeSet::new();
        for target in &self.render_targets {
            target.validate(trust_level)?;
            if !render_targets.insert(target.render_target_id().to_owned()) {
                return Err(ContractValidationError::new(
                    "render_targets",
                    "must be unique",
                ));
            }
        }
        let tool_slices = self
            .tool_requirements
            .iter()
            .flat_map(ComponentToolRequirement::declared_feature_slices)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let backend_slices = self
            .backend_capability_requirements
            .iter()
            .flat_map(|requirement| requirement.feature_slices.iter().cloned())
            .collect::<BTreeSet<_>>();
        let declared_slices = tool_slices
            .union(&backend_slices)
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut surface_ids = BTreeSet::new();
        for surface in &self.surfaces {
            surface.validate(component_id, &render_targets, &declared_slices)?;
            if !surface_ids.insert(surface.surface_id.clone()) {
                return Err(ContractValidationError::new(
                    "surfaces",
                    "must be unique by surface_id",
                ));
            }
        }
        for requirement in &self.tool_requirements {
            requirement.validate()?;
        }
        for requirement in &self.backend_capability_requirements {
            requirement.validate()?;
        }
        if self.content_tools.len() > COMPONENT_MAX_CONTENT_TOOLS {
            return Err(ContractValidationError::new(
                "content_tools",
                "contains too many tools",
            ));
        }
        let mut content_tool_ids = BTreeSet::new();
        for tool in &self.content_tools {
            tool.validate(component_id)?;
            if !content_tool_ids.insert(tool.tool_id.clone()) {
                return Err(ContractValidationError::new(
                    "content_tools",
                    "must be unique by tool_id",
                ));
            }
        }
        if let Some(formats) = &self.document_formats {
            formats.validate()?;
        }
        Ok(())
    }
}

impl ComponentAuthorRenderTarget {
    fn validate(&self, trust_level: ComponentTrustLevel) -> Result<(), ContractValidationError> {
        validate_namespace("render_target_id", self.render_target_id())?;
        match (trust_level, self) {
            (ComponentTrustLevel::System, Self::HostBuiltin { renderer_id, .. }) => {
                validate_namespace("renderer_id", renderer_id)
            }
            (
                ComponentTrustLevel::TrustedLocal,
                Self::TrustedLocalBundle {
                    bundle_id,
                    export_id,
                    ..
                },
            ) => {
                validate_namespace("bundle_id", bundle_id)?;
                validate_identifier("export_id", export_id)
            }
            (ComponentTrustLevel::Declarative, Self::Declarative { schema_id, .. }) => {
                validate_namespace("schema_id", schema_id)
            }
            _ => Err(ContractValidationError::new(
                "render_targets",
                "do not match component trust level",
            )),
        }
    }
}

impl ComponentSurfaceDefinition {
    fn validate(
        &self,
        component_id: &str,
        render_targets: &BTreeSet<String>,
        declared_slices: &BTreeSet<String>,
    ) -> Result<(), ContractValidationError> {
        validate_namespace("surface_id", &self.surface_id)?;
        if !self
            .surface_id
            .starts_with(&format!("{component_id}.surface."))
        {
            return Err(ContractValidationError::new(
                "surface_id",
                "must belong to the component",
            ));
        }
        if self.host_kinds.is_empty()
            || has_duplicates(&self.host_kinds)
            || self.host_kinds.contains(&ComponentViewKind::Summary)
        {
            return Err(ContractValidationError::new(
                "host_kinds",
                "must contain unique window or full_page hosts",
            ));
        }
        if !render_targets.contains(&self.render_target_id) {
            return Err(ContractValidationError::new(
                "render_target_id",
                "must reference a declared target",
            ));
        }
        validate_unique_namespaces("tool_feature_slices", &self.tool_feature_slices)?;
        if self
            .tool_feature_slices
            .iter()
            .any(|slice| !declared_slices.contains(slice))
        {
            return Err(ContractValidationError::new(
                "tool_feature_slices",
                "must be declared by a dependency",
            ));
        }
        validate_unique_namespaces("visible_fields", &self.visible_fields)?;
        validate_unique_namespaces("submit_commands", &self.submit_commands)?;
        if has_duplicates(&self.activity_projection) {
            return Err(ContractValidationError::new(
                "activity_projection",
                "must be unique",
            ));
        }
        Ok(())
    }
}

impl ComponentToolRequirement {
    /// Declared authority includes optional slices; availability still comes from the host.
    pub fn declared_feature_slices(&self) -> impl Iterator<Item = &str> {
        self.feature_slices
            .iter()
            .chain(&self.optional_feature_slices)
            .map(String::as_str)
    }

    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("package_id", &self.package_id)?;
        validate_text("version_requirement", &self.version_requirement, 128)?;
        validate_unique_namespaces("feature_slices", &self.feature_slices)?;
        validate_unique_namespaces("optional_feature_slices", &self.optional_feature_slices)?;
        if self
            .optional_feature_slices
            .iter()
            .any(|slice| self.feature_slices.contains(slice))
        {
            return Err(ContractValidationError::new(
                "optional_feature_slices",
                "must not overlap feature_slices",
            ));
        }
        Ok(())
    }
}

impl ComponentBackendCapabilityRequirement {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("capability_id", &self.capability_id)?;
        validate_text("version_requirement", &self.version_requirement, 128)?;
        validate_unique_namespaces("feature_slices", &self.feature_slices)
    }
}

impl ComponentContentToolDefinition {
    fn validate(&self, component_id: &str) -> Result<(), ContractValidationError> {
        validate_namespace("tool_id", &self.tool_id)?;
        if !self
            .tool_id
            .starts_with(&format!("{component_id}.content."))
        {
            return Err(ContractValidationError::new(
                "tool_id",
                "must belong to the component content namespace",
            ));
        }
        validate_text("version", &self.version, 32)?;
        validate_text("purpose", &self.purpose, 512)?;
        validate_relative_schema_ref("input_schema_ref", &self.input_schema_ref)?;
        validate_relative_schema_ref("output_schema_ref", &self.output_schema_ref)?;
        validate_unique_namespaces("required_permissions", &self.required_permissions)?;
        let expected_semantics = match self.runtime_kind {
            ComponentContentToolRuntimeKind::RichDocumentInspect => (
                ComponentContentToolMode::Read,
                false,
                ComponentConfirmationPolicy::NotRequired,
            ),
            ComponentContentToolRuntimeKind::RichDocumentPatch
            | ComponentContentToolRuntimeKind::InstanceCommand => (
                ComponentContentToolMode::Write,
                true,
                ComponentConfirmationPolicy::BeforeExecution,
            ),
        };
        if (
            self.mode,
            self.requires_expected_revision,
            self.confirmation_policy,
        ) != expected_semantics
        {
            return Err(ContractValidationError::new(
                "runtime_kind",
                "does not match the declared mode, revision, and confirmation semantics",
            ));
        }
        if self.mode == ComponentContentToolMode::Write
            && (!self.requires_expected_revision
                || self.confirmation_policy != ComponentConfirmationPolicy::BeforeExecution)
        {
            return Err(ContractValidationError::new(
                "content_tools",
                "write tools require revision and confirmation",
            ));
        }
        if self.max_result_bytes == 0 || self.max_result_bytes > 1_048_576 {
            return Err(ContractValidationError::new(
                "max_result_bytes",
                "is outside supported bounds",
            ));
        }
        Ok(())
    }
}

impl ComponentDocumentFormatsDefinition {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mime("canonical_format", &self.canonical_format)?;
        for format in self.import.iter().chain(&self.export) {
            format.validate()?;
        }
        Ok(())
    }
}

impl ComponentDocumentFormatDefinition {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_mime("format_id", &self.format_id)?;
        if self.extensions.is_empty()
            || has_duplicates(&self.extensions)
            || self.extensions.iter().any(|extension| {
                extension.is_empty()
                    || extension.len() > 16
                    || !extension.chars().all(|character| {
                        character.is_ascii_lowercase() || character.is_ascii_digit()
                    })
            })
        {
            return Err(ContractValidationError::new(
                "extensions",
                "must be unique lowercase file extensions",
            ));
        }
        validate_text("degradation", &self.degradation, 512)
    }
}

impl ComponentInstanceRules {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if matches!(
            self.cardinality,
            ComponentInstancePolicy::Limited { max_instances: 0 }
        ) {
            return Err(ContractValidationError::new(
                "cardinality",
                "limited max_instances must be greater than zero",
            ));
        }
        self.status_summary.validate()?;
        if self.resource_budget.max_background_tasks > 8 {
            return Err(ContractValidationError::new(
                "max_background_tasks",
                "must not exceed eight",
            ));
        }
        Ok(())
    }
}

impl ComponentStatusSummaryDefinition {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version == 0
            || self.max_bytes == 0
            || self.max_bytes > COMPONENT_MAX_STATUS_BYTES
            || self.fields.len() > COMPONENT_STATUS_MAX_PROJECTION_FIELDS
            || self.update_debounce_ms > 10_000
        {
            return Err(ContractValidationError::new(
                "status_summary",
                "is outside supported bounds",
            ));
        }
        validate_relative_schema_ref("schema_ref", &self.schema_ref)?;
        validate_unique_identifiers("fields", &self.fields)?;
        if self.fields.iter().any(|field| {
            !field
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        }) {
            return Err(ContractValidationError::new(
                "fields",
                "must contain unqualified lowercase projection field names",
            ));
        }
        Ok(())
    }
}

impl NormalizedAuthorComponentStatus {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version == 0 {
            return Err(ContractValidationError::new(
                "schema_version",
                "must be greater than zero",
            ));
        }
        validate_namespace("component_id", &self.component_id)?;
        validate_identifier("instance_id", &self.instance_id)?;
        if self.instance_revision == 0 {
            return Err(ContractValidationError::new(
                "instance_revision",
                "must be greater than zero",
            ));
        }
        if self.status_revision == Some(0) {
            return Err(ContractValidationError::new(
                "status_revision",
                "must be null or greater than zero",
            ));
        }
        let Some(projection) = &self.projection else {
            return Ok(());
        };
        if projection.len() > COMPONENT_STATUS_MAX_PROJECTION_FIELDS {
            return Err(ContractValidationError::new(
                "projection",
                "contains too many fields",
            ));
        }
        for field in projection.keys() {
            validate_identifier("projection", field)?;
            if !field
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            {
                return Err(ContractValidationError::new(
                    "projection",
                    "field names must be unqualified lowercase identifiers",
                ));
            }
        }
        let serialized = serde_json::to_vec(projection)
            .map_err(|_| ContractValidationError::new("projection", "must be serializable JSON"))?;
        if serialized.len() > COMPONENT_MAX_STATUS_BYTES as usize {
            return Err(ContractValidationError::new(
                "projection",
                "exceeds the global status byte limit",
            ));
        }
        Ok(())
    }
}

impl ComponentViewportStylesDefinition {
    fn validate(
        &self,
        surfaces: &[ComponentSurfaceDefinition],
    ) -> Result<(), ContractValidationError> {
        validate_namespace("default_style_id", &self.default_style_id)?;
        if self.profiles.is_empty() || self.profiles.len() > COMPONENT_MAX_VIEWPORT_STYLES {
            return Err(ContractValidationError::new(
                "profiles",
                "must contain a bounded non-empty list",
            ));
        }
        let surface_map = surfaces
            .iter()
            .map(|surface| (surface.surface_id.as_str(), surface))
            .collect::<BTreeMap<_, _>>();
        let mut profile_ids = BTreeSet::new();
        for profile in &self.profiles {
            profile.validate(&surface_map)?;
            if !profile_ids.insert(profile.style_profile_id.clone()) {
                return Err(ContractValidationError::new(
                    "profiles",
                    "must be unique by style_profile_id",
                ));
            }
        }
        if !profile_ids.contains(&self.default_style_id) {
            return Err(ContractValidationError::new(
                "default_style_id",
                "must reference a declared profile",
            ));
        }
        let expected_defaults = surfaces
            .iter()
            .flat_map(|surface| {
                surface
                    .host_kinds
                    .iter()
                    .map(|host_kind| (surface.surface_id.clone(), *host_kind))
            })
            .collect::<Vec<_>>();
        let mut defaults = Vec::<(String, ComponentViewKind)>::new();
        for default in &self.surface_defaults {
            if !surface_map
                .get(default.surface_id.as_str())
                .is_some_and(|surface| surface.host_kinds.contains(&default.host_kind))
                || !self.profiles.iter().any(|profile| {
                    profile.style_profile_id == default.style_profile_id
                        && profile.target_surface_id == default.surface_id
                        && profile.host_kinds.contains(&default.host_kind)
                })
                || defaults.iter().any(|(surface_id, host_kind)| {
                    surface_id == &default.surface_id && *host_kind == default.host_kind
                })
            {
                return Err(ContractValidationError::new(
                    "surface_defaults",
                    "must uniquely reference compatible surfaces and profiles",
                ));
            }
            defaults.push((default.surface_id.clone(), default.host_kind));
        }
        if defaults.len() != expected_defaults.len()
            || expected_defaults
                .iter()
                .any(|expected| !defaults.iter().any(|actual| actual == expected))
        {
            return Err(ContractValidationError::new(
                "surface_defaults",
                "must define exactly one compatible profile for every declared surface host",
            ));
        }
        Ok(())
    }
}

impl ComponentViewportStyleDefinition {
    fn validate(
        &self,
        surfaces: &BTreeMap<&str, &ComponentSurfaceDefinition>,
    ) -> Result<(), ContractValidationError> {
        validate_namespace("style_profile_id", &self.style_profile_id)?;
        validate_text("display_name", &self.display_name, 128)?;
        validate_text("purpose", &self.purpose, 256)?;
        let surface = surfaces
            .get(self.target_surface_id.as_str())
            .ok_or_else(|| {
                ContractValidationError::new("target_surface_id", "must reference a surface")
            })?;
        if self.host_kinds.is_empty()
            || has_duplicates(&self.host_kinds)
            || self
                .host_kinds
                .iter()
                .any(|kind| !surface.host_kinds.contains(kind))
        {
            return Err(ContractValidationError::new(
                "host_kinds",
                "must be a non-empty subset of the surface hosts",
            ));
        }
        validate_unique_namespaces("information_fields", &self.information_fields)?;
        if self
            .information_fields
            .iter()
            .any(|field| !surface.visible_fields.contains(field))
        {
            return Err(ContractValidationError::new(
                "information_fields",
                "must be a subset of surface visible_fields",
            ));
        }
        self.geometry.validate()?;
        validate_unique_namespaces("effect_ids", &self.effect_ids)
    }
}

fn validate_text(
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max_len || value.contains('\0') {
        return Err(ContractValidationError::new(
            field,
            "must be bounded non-empty text",
        ));
    }
    Ok(())
}

fn validate_style_scope(value: &str) -> Result<(), ContractValidationError> {
    let Some(class_name) = value.strip_prefix('.') else {
        return Err(ContractValidationError::new(
            "style_scope",
            "must be a single CSS class selector",
        ));
    };
    if class_name.len() < 3
        || class_name.len() > 96
        || !class_name
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase())
        || !class_name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(ContractValidationError::new(
            "style_scope",
            "must be a bounded lowercase CSS class selector",
        ));
    }
    Ok(())
}

fn validate_unique_namespaces(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    if has_duplicates(values) {
        return Err(ContractValidationError::new(field, "must be unique"));
    }
    for value in values {
        validate_namespace(field, value)?;
    }
    Ok(())
}

fn validate_unique_identifiers(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    if has_duplicates(values) {
        return Err(ContractValidationError::new(field, "must be unique"));
    }
    for value in values {
        validate_identifier(field, value)?;
    }
    Ok(())
}

fn validate_relative_schema_ref(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 256
        || value.contains('\\')
        || value.starts_with('/')
        || value
            .split('/')
            .any(|segment| segment.is_empty() || segment == "..")
    {
        return Err(ContractValidationError::new(
            field,
            "must be a bounded relative path",
        ));
    }
    Ok(())
}

fn validate_mime(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 192
        || !value.is_ascii()
        || !value.contains('/')
        || value.chars().any(char::is_whitespace)
    {
        return Err(ContractValidationError::new(
            field,
            "must be a MIME identifier",
        ));
    }
    Ok(())
}

fn has_duplicates<T: PartialEq>(values: &[T]) -> bool {
    values
        .iter()
        .enumerate()
        .any(|(index, value)| values[..index].contains(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn author_surface(host_kinds: Vec<ComponentViewKind>) -> ComponentSurfaceDefinition {
        ComponentSurfaceDefinition {
            surface_id: "yichen.sample.surface.editor".into(),
            host_kinds,
            render_target_id: "yichen.sample.render.editor".into(),
            tool_feature_slices: vec![],
            visible_fields: vec![],
            submit_commands: vec![],
            activity_projection: vec![],
        }
    }

    fn viewport_styles() -> ComponentViewportStylesDefinition {
        ComponentViewportStylesDefinition {
            default_style_id: "yichen.sample.style.focus".into(),
            surface_defaults: vec![
                ComponentSurfaceStyleDefault {
                    surface_id: "yichen.sample.surface.editor".into(),
                    host_kind: ComponentViewKind::Window,
                    style_profile_id: "yichen.sample.style.focus".into(),
                },
                ComponentSurfaceStyleDefault {
                    surface_id: "yichen.sample.surface.editor".into(),
                    host_kind: ComponentViewKind::FullPage,
                    style_profile_id: "yichen.sample.style.focus".into(),
                },
            ],
            profiles: vec![ComponentViewportStyleDefinition {
                style_profile_id: "yichen.sample.style.focus".into(),
                display_name: "Focus".into(),
                purpose: "Long-form editing".into(),
                target_surface_id: "yichen.sample.surface.editor".into(),
                host_kinds: vec![ComponentViewKind::Window, ComponentViewKind::FullPage],
                information_fields: vec![],
                geometry: ComponentViewGeometry {
                    min_width: 480,
                    min_height: 360,
                    default_width: 900,
                    default_height: 700,
                    max_width: None,
                    max_height: None,
                    resizable: true,
                },
                information_density: ComponentInformationDensity::Full,
                background_policy: ComponentBackgroundPolicy::None,
                effect_ids: vec![],
            }],
        }
    }

    #[test]
    fn optional_tool_slices_preserve_legacy_author_wire_and_extend_declared_authority() {
        let legacy = r#"{"package_id":"yichen.music","version_requirement":"^0.1","requirement":"required","feature_slices":["music.playback","music.source.local"]}"#;
        let mut requirement: ComponentToolRequirement =
            serde_json::from_str(legacy).expect("legacy requirement");
        assert!(requirement.optional_feature_slices.is_empty());
        assert_eq!(serde_json::to_string(&requirement).expect("serialize"), legacy);
        requirement.optional_feature_slices = vec!["music.source.network".to_owned()];
        requirement.validate().expect("optional extension");
        assert_eq!(
            requirement.declared_feature_slices().collect::<Vec<_>>(),
            vec![
                "music.playback",
                "music.source.local",
                "music.source.network"
            ]
        );
    }

    #[test]
    fn optional_tool_slices_reject_duplicates_overlap_and_invalid_names() {
        let legacy = r#"{"package_id":"yichen.music","version_requirement":"^0.1","requirement":"required","feature_slices":["music.playback","music.source.local"]}"#;
        let requirement: ComponentToolRequirement =
            serde_json::from_str(legacy).expect("legacy requirement");
        for slices in [
            vec!["music.playback".to_owned()],
            vec![
                "music.source.network".to_owned(),
                "music.source.network".to_owned(),
            ],
            vec!["music..network".to_owned()],
        ] {
            let mut invalid = requirement.clone();
            invalid.optional_feature_slices = slices;
            assert_eq!(
                invalid
                    .validate()
                    .expect_err("invalid optional slices")
                    .field(),
                "optional_feature_slices"
            );
        }
        #[cfg(not(feature = "typescript"))]
        assert!(
            serde_json::from_value::<ComponentBackendCapabilityRequirement>(serde_json::json!({
                "capability_id": "backend.sample",
                "version_requirement": "^1.0",
                "requirement": "required",
                "feature_slices": [],
                "optional_feature_slices": ["backend.extension"]
            }))
            .is_err()
        );
    }

    #[test]
    fn style_profiles_have_no_permission_or_tool_fields() {
        let value = serde_json::to_value(ComponentViewportStyleDefinition {
            style_profile_id: "yichen.sample.style.focus".into(),
            display_name: "Focus".into(),
            purpose: "Long-form editing".into(),
            target_surface_id: "yichen.sample.surface.editor".into(),
            host_kinds: vec![ComponentViewKind::Window],
            information_fields: vec!["document.body".into()],
            geometry: ComponentViewGeometry {
                min_width: 480,
                min_height: 360,
                default_width: 900,
                default_height: 700,
                max_width: None,
                max_height: None,
                resizable: true,
            },
            information_density: ComponentInformationDensity::Full,
            background_policy: ComponentBackgroundPolicy::None,
            effect_ids: vec![],
        })
        .expect("serialize");
        let object = value.as_object().expect("object");
        assert!(!object.contains_key("commands"));
        assert!(!object.contains_key("tool_requirements"));
        assert!(!object.contains_key("permissions"));
    }

    #[test]
    fn write_content_tools_require_revision_and_confirmation() {
        let tool = ComponentContentToolDefinition {
            tool_id: "yichen.sample.content.patch".into(),
            version: "0.2.0".into(),
            mode: ComponentContentToolMode::Write,
            runtime_kind: ComponentContentToolRuntimeKind::RichDocumentPatch,
            purpose: "Patch the current document".into(),
            input_schema_ref: "schemas/patch.input.json".into(),
            output_schema_ref: "schemas/patch.output.json".into(),
            required_permissions: vec!["component.sample.write".into()],
            confirmation_policy: ComponentConfirmationPolicy::NotRequired,
            requires_expected_revision: false,
            max_result_bytes: 65_536,
        };
        assert_eq!(
            tool.validate("yichen.sample")
                .expect_err("must reject")
                .field(),
            "runtime_kind"
        );
    }

    #[test]
    fn declarative_runtime_kinds_enforce_their_security_semantics() {
        let mut tool = ComponentContentToolDefinition {
            tool_id: "yichen.sample.content.command".into(),
            version: "0.2.0".into(),
            mode: ComponentContentToolMode::Write,
            runtime_kind: ComponentContentToolRuntimeKind::InstanceCommand,
            purpose: "Queue a bounded instance command".into(),
            input_schema_ref: "schemas/command.input.json".into(),
            output_schema_ref: "schemas/command.output.json".into(),
            required_permissions: vec!["component.sample.command.write".into()],
            confirmation_policy: ComponentConfirmationPolicy::BeforeExecution,
            requires_expected_revision: true,
            max_result_bytes: 65_536,
        };
        tool.validate("yichen.sample").expect("valid command tool");
        tool.mode = ComponentContentToolMode::Read;
        assert_eq!(
            tool.validate("yichen.sample")
                .expect_err("kind mismatch")
                .field(),
            "runtime_kind"
        );
    }

    #[test]
    fn status_summary_fields_are_unqualified_projection_names() {
        let mut definition = ComponentStatusSummaryDefinition {
            schema_version: 1,
            schema_ref: "schemas/instance-status.schema.json".into(),
            max_bytes: 16_384,
            update_debounce_ms: 300,
            fields: vec!["dirty".into(), "draft_presence".into(), "word_count".into()],
        };
        definition.validate().expect("unqualified fields");

        definition.fields[2] = "yichen.sample.word_count".into();
        assert_eq!(
            definition
                .validate()
                .expect_err("component prefixes do not belong in fields")
                .field(),
            "fields"
        );
    }

    #[test]
    fn status_summary_byte_limit_reserves_the_runtime_tool_wrapper() {
        let mut definition = ComponentStatusSummaryDefinition {
            schema_version: 1,
            schema_ref: "schemas/instance-status.schema.json".into(),
            max_bytes: COMPONENT_MAX_STATUS_BYTES,
            update_debounce_ms: 300,
            fields: vec!["payload".into()],
        };
        definition.validate().expect("legal status byte ceiling");

        definition.max_bytes = COMPONENT_MAX_STATUS_BYTES + 1;
        assert_eq!(
            definition
                .validate()
                .expect_err("status bytes must fit the public tool result")
                .field(),
            "status_summary"
        );

        let projection_overhead = serde_json::to_vec(&serde_json::json!({"payload": ""}))
            .expect("projection overhead")
            .len();
        let status = NormalizedAuthorComponentStatus {
            schema_version: 1,
            component_id: "yichen.sample".into(),
            instance_id: "instance-01".into(),
            instance_revision: u64::MAX,
            lifecycle_state: InstanceLifecycle::PendingDestroy,
            status_revision: Some(u64::MAX),
            projection: Some(BTreeMap::from([(
                "payload".into(),
                Value::String(
                    "x".repeat(COMPONENT_MAX_STATUS_BYTES as usize - projection_overhead),
                ),
            )])),
        };
        status.validate().expect("maximum legal projection");
        assert_eq!(
            serde_json::to_vec(status.projection.as_ref().expect("projection"))
                .expect("serialized projection")
                .len(),
            COMPONENT_MAX_STATUS_BYTES as usize
        );
        assert!(
            serde_json::to_vec(&status)
                .expect("serialized status wrapper")
                .len()
                <= COMPONENT_STATUS_TOOL_RESULT_MAX_BYTES as usize
        );
    }

    #[test]
    fn surface_defaults_exactly_cover_every_declared_surface_host() {
        let surfaces = vec![author_surface(vec![
            ComponentViewKind::Window,
            ComponentViewKind::FullPage,
        ])];
        viewport_styles()
            .validate(&surfaces)
            .expect("complete defaults");

        let mut missing = viewport_styles();
        missing.surface_defaults.pop();
        assert_eq!(
            missing
                .validate(&surfaces)
                .expect_err("missing full-page default")
                .field(),
            "surface_defaults"
        );

        let mut duplicate = viewport_styles();
        duplicate
            .surface_defaults
            .push(duplicate.surface_defaults[0].clone());
        assert_eq!(
            duplicate
                .validate(&surfaces)
                .expect_err("duplicate window default")
                .field(),
            "surface_defaults"
        );

        let mut extra = viewport_styles();
        extra.surface_defaults.push(ComponentSurfaceStyleDefault {
            surface_id: "yichen.sample.surface.editor".into(),
            host_kind: ComponentViewKind::Summary,
            style_profile_id: "yichen.sample.style.focus".into(),
        });
        assert_eq!(
            extra
                .validate(&surfaces)
                .expect_err("summary is not an author host")
                .field(),
            "surface_defaults"
        );
    }

    #[test]
    fn author_surfaces_reject_summary_hosts() {
        let render_targets = BTreeSet::from(["yichen.sample.render.editor".to_owned()]);
        assert_eq!(
            author_surface(vec![ComponentViewKind::Summary])
                .validate("yichen.sample", &render_targets, &BTreeSet::new())
                .expect_err("summary host")
                .field(),
            "host_kinds"
        );
    }

    #[test]
    fn normalized_author_status_is_strict_and_projection_bounded() {
        let status = NormalizedAuthorComponentStatus {
            schema_version: 1,
            component_id: "yichen.sample".into(),
            instance_id: "instance-01".into(),
            instance_revision: 3,
            lifecycle_state: InstanceLifecycle::Active,
            status_revision: Some(2),
            projection: Some(BTreeMap::from([
                ("dirty".into(), Value::Bool(true)),
                ("title".into(), Value::String("Draft".into())),
            ])),
        };
        status.validate().expect("valid normalized status");

        let mut unknown_field = serde_json::to_value(&status).expect("serialize status");
        unknown_field["content"] = Value::String("must not be exposed".into());
        assert!(
            serde_json::from_value::<NormalizedAuthorComponentStatus>(unknown_field).is_err(),
            "the public wrapper must reject unknown top-level fields"
        );

        let mut oversized = status;
        oversized.projection = Some(
            (0..=COMPONENT_STATUS_MAX_PROJECTION_FIELDS)
                .map(|index| (format!("field_{index}"), Value::Bool(true)))
                .collect(),
        );
        assert_eq!(
            oversized
                .validate()
                .expect_err("projection field limit")
                .field(),
            "projection"
        );
    }
}
