use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::instance_runtime::InstanceStatusDraft;
use crate::validation::{validate_identifier, validate_namespace};

pub const COMPONENT_MANIFEST_VERSION: u16 = 1;
pub const COMPONENT_INSTANCE_CONTRACT_VERSION: u16 = 1;
pub const COMPONENT_INSTANCE_LABEL_MAX_CHARS: usize = 96;
pub const COMPONENT_PACKAGE_CONTRACT_VERSION: u16 = 1;
pub const COMPONENT_PACKAGE_MAX_FILES: usize = 64;
pub const COMPONENT_PACKAGE_MAX_FILE_BYTES: usize = 262_144;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentTrustLevel {
    System,
    TrustedLocal,
    Declarative,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ComponentRenderTarget {
    HostBuiltin {
        renderer_id: String,
    },
    TrustedLocalBundle {
        bundle_id: String,
        export_id: String,
    },
    Declarative {
        schema_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub enum ComponentInstancePolicy {
    Singleton,
    Multi,
    Limited { max_instances: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInstanceScope {
    Person,
    Workspace,
    DesktopSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentWorkspaceApplicability {
    PersonalOnly,
    ServerOnly,
    Universal,
    AdminOnly,
}

/// Declares whether a component may be projected by its owning workspace.
/// Runtime authorization and an authenticated workspace session are still
/// required before an opted-in component is actually exposed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentServiceMode {
    #[default]
    LocalOnly,
    WorkspaceService,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentDependencyKind {
    StandardTool,
    BackendCapability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentDependencyRequirement {
    Required,
    Optional,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentDependency {
    pub kind: ComponentDependencyKind,
    pub dependency_id: String,
    pub version_requirement: String,
    pub requirement: ComponentDependencyRequirement,
    pub feature_slices: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_feature_slices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentViewKind {
    Window,
    Summary,
    FullPage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewGeometry {
    pub min_width: u16,
    pub min_height: u16,
    pub default_width: u16,
    pub default_height: u16,
    pub max_width: Option<u16>,
    pub max_height: Option<u16>,
    pub resizable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentActivityProjectionField {
    Workspace,
    Component,
    Instance,
    View,
    PageMode,
    SelectionReference,
    CapabilitySummary,
    CommittedTitle,
    CommittedSummary,
    DraftPresence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentBackgroundPolicy {
    None,
    UserImageAllowed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewDefinition {
    pub view_id: String,
    pub component_version_requirement: String,
    pub kind: ComponentViewKind,
    pub geometry: ComponentViewGeometry,
    pub render_target: ComponentRenderTarget,
    pub tool_feature_slices: Vec<String>,
    pub visible_fields: Vec<String>,
    pub submit_commands: Vec<String>,
    pub style_profile_ref: String,
    pub background_policy: ComponentBackgroundPolicy,
    pub effect_ids: Vec<String>,
    pub activity_projection: Vec<ComponentActivityProjectionField>,
    pub extension_slot_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentManifest {
    pub manifest_version: u16,
    pub component_id: String,
    pub component_version: String,
    pub display_name: String,
    pub summary: String,
    pub icon_ref: String,
    pub provider_id: String,
    pub trust_level: ComponentTrustLevel,
    pub instance_policy: ComponentInstancePolicy,
    pub instance_scope: ComponentInstanceScope,
    pub workspace_applicability: ComponentWorkspaceApplicability,
    #[serde(default)]
    pub service_mode: ComponentServiceMode,
    pub temporary_identity_allowed: bool,
    pub dependencies: Vec<ComponentDependency>,
    pub views: Vec<ComponentViewDefinition>,
    pub migration_ref: Option<String>,
    pub resource_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_types: Vec<crate::standard_task::StandardTaskTypeDeclaration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentPackageKind {
    Component,
    ComponentViewStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentPackageTarget {
    pub component_id: String,
    pub component_version_requirement: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentPackageFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentPackageDraft {
    pub contract_version: u16,
    pub package_id: String,
    pub package_kind: ComponentPackageKind,
    pub target: ComponentPackageTarget,
    pub files: Vec<ComponentPackageFile>,
    pub package_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewStylePackage {
    pub contract_version: u16,
    pub package_id: String,
    pub target: ComponentPackageTarget,
    pub display_name: String,
    pub geometry: ComponentViewGeometry,
    pub style_profile_ref: String,
    pub background_policy: ComponentBackgroundPolicy,
    pub effect_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentPackageUploadDraft {
    pub contract_version: u16,
    pub package_id: String,
    pub repository_id: String,
    pub package_kind: ComponentPackageKind,
    pub target: ComponentPackageTarget,
    pub zip_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub zip_size_bytes: u64,
    pub requires_llm_review: bool,
    pub requires_user_confirmation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ComponentCatalogBinding {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub catalog_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ComponentSummary {
    pub component_id: String,
    pub component_version: String,
    pub display_name: String,
    pub summary: String,
    pub icon_ref: String,
    pub provider_id: String,
    pub trust_level: ComponentTrustLevel,
    pub instance_policy: ComponentInstancePolicy,
    pub instance_scope: ComponentInstanceScope,
    pub workspace_applicability: ComponentWorkspaceApplicability,
    #[serde(default)]
    pub service_mode: ComponentServiceMode,
    pub temporary_identity_allowed: bool,
    pub enabled: bool,
    pub view_ids: Vec<String>,
    /// Strict catalog projection metadata for every declared runtime view.
    /// Views sharing a `surface_id` are alternate hosts for the same content
    /// surface and therefore replace, rather than duplicate, one another.
    pub views: Vec<ComponentViewSummary>,
    pub default_view_id: String,
    pub default_viewport_style_id: String,
    pub viewport_styles: Vec<ComponentViewportStyleSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewSummary {
    pub view_id: String,
    pub surface_id: String,
    pub kind: ComponentViewKind,
    pub default_viewport_style_id: String,
}

/// Catalog-safe description of a visual projection. A viewport style may
/// change geometry and presentation, but never component permissions,
/// commands, dependencies, or instance cardinality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewportStyleSummary {
    pub viewport_style_id: String,
    pub display_name: String,
    pub purpose: String,
    pub supported_view_ids: Vec<String>,
    pub geometry: ComponentViewGeometry,
    pub style_profile_ref: String,
    pub background_policy: ComponentBackgroundPolicy,
    pub effect_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ComponentCatalogSnapshot {
    pub catalog: ComponentCatalogBinding,
    pub components: Vec<ComponentSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentCatalogRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentDependencyAvailability {
    pub kind: ComponentDependencyKind,
    pub dependency_id: String,
    pub version: String,
    pub enabled: bool,
    pub feature_slices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentDependencyIssueKind {
    Missing,
    Disabled,
    VersionMismatch,
    MissingFeature,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentDependencyIssue {
    pub kind: ComponentDependencyKind,
    pub dependency_id: String,
    pub requirement: ComponentDependencyRequirement,
    pub issue: ComponentDependencyIssueKind,
    pub requested_version: String,
    pub available_version: Option<String>,
    pub missing_feature_slices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentDependencyResolution {
    pub ready: bool,
    pub issues: Vec<ComponentDependencyIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInstanceState {
    Active,
    Suspended,
    BlockedDependency,
    DisabledComponent,
    PendingDestroy,
    Destroyed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceRecord {
    pub contract_version: u16,
    pub instance_id: String,
    pub component_id: String,
    pub component_version: String,
    pub person_id: String,
    pub workspace_id: String,
    pub desktop_session_id: String,
    #[serde(default)]
    pub instance_label: Option<String>,
    pub state: ComponentInstanceState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCreateRequest {
    pub catalog: ComponentCatalogBinding,
    pub component_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInstanceCreateStatus {
    Created,
    Existing,
    BlockedDependency,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceCreateResult {
    pub status: ComponentInstanceCreateStatus,
    pub instance: Option<ComponentInstanceRecord>,
    pub dependencies: ComponentDependencyResolution,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceListRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceListResult {
    pub instances: Vec<ComponentInstanceRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentInstanceControlAction {
    Suspend,
    Resume,
    Destroy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceControlRequest {
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub action: ComponentInstanceControlAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceControlResult {
    pub instance: ComponentInstanceRecord,
    pub released_bindings: Vec<ComponentViewBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceMetadataUpdateRequest {
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[serde(default)]
    pub instance_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceMetadataUpdateResult {
    pub instance: ComponentInstanceRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceStatusGetRequest {
    pub instance_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentInstanceStatusPublishRequest {
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_runtime_revision: u64,
    pub status: InstanceStatusDraft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentViewBindingState {
    Active,
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewBinding {
    pub binding_id: String,
    pub instance_id: String,
    pub component_id: String,
    pub component_version: String,
    pub title: String,
    pub view_id: String,
    pub view_kind: ComponentViewKind,
    pub trust_level: ComponentTrustLevel,
    pub render_target: ComponentRenderTarget,
    pub geometry: ComponentViewGeometry,
    pub desktop_session_id: String,
    pub logical_desktop_id: String,
    pub viewport_style_id: String,
    pub style_profile_ref: String,
    pub background_policy: ComponentBackgroundPolicy,
    pub effect_ids: Vec<String>,
    pub state: ComponentViewBindingState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewActivateRequest {
    pub instance_id: String,
    pub view_id: String,
    pub logical_desktop_id: String,
    pub viewport_style_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_instance_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentViewReleaseRequest {
    pub binding_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_binding_revision: u64,
}

impl ComponentCatalogBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.catalog_hash.len() != 64
            || !self
                .catalog_hash
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || self.catalog_hash.bytes().all(|byte| byte == b'0')
        {
            return Err(ContractValidationError::new(
                "catalog_hash",
                "must be a non-zero lowercase SHA-256",
            ));
        }
        Ok(())
    }
}

impl ComponentDependencyAvailability {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("dependency_id", &self.dependency_id)?;
        validate_text("version", &self.version, 32)?;
        validate_namespace_list("feature_slices", &self.feature_slices)
    }
}

impl ComponentDependencyResolution {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.issues.windows(2).any(|pair| {
            (pair[0].kind, pair[0].dependency_id.as_str())
                >= (pair[1].kind, pair[1].dependency_id.as_str())
        }) {
            return Err(ContractValidationError::new(
                "issues",
                "must be sorted and unique",
            ));
        }
        for issue in &self.issues {
            issue.validate()?;
        }
        let has_required_issue = self
            .issues
            .iter()
            .any(|issue| issue.requirement == ComponentDependencyRequirement::Required);
        if self.ready == has_required_issue {
            return Err(ContractValidationError::new(
                "ready",
                "must be false exactly when a required dependency has an issue",
            ));
        }
        Ok(())
    }
}

impl ComponentDependencyIssue {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("dependency_id", &self.dependency_id)?;
        validate_text("requested_version", &self.requested_version, 64)?;
        if let Some(version) = &self.available_version {
            validate_text("available_version", version, 32)?;
        }
        validate_namespace_list("missing_feature_slices", &self.missing_feature_slices)?;
        if self.issue == ComponentDependencyIssueKind::MissingFeature
            && self.missing_feature_slices.is_empty()
        {
            return Err(ContractValidationError::new(
                "missing_feature_slices",
                "must identify at least one missing feature",
            ));
        }
        if self.issue != ComponentDependencyIssueKind::MissingFeature
            && !self.missing_feature_slices.is_empty()
        {
            return Err(ContractValidationError::new(
                "missing_feature_slices",
                "is only valid for missing_feature",
            ));
        }
        Ok(())
    }
}

impl ComponentInstanceRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != COMPONENT_INSTANCE_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_identifier("instance_id", &self.instance_id)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_text("component_version", &self.component_version, 32)?;
        validate_identifier("person_id", &self.person_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("desktop_session_id", &self.desktop_session_id)?;
        validate_stored_instance_label(self.instance_label.as_deref())?;
        if self.revision == 0 {
            return Err(ContractValidationError::new(
                "revision",
                "must be greater than zero",
            ));
        }
        if self.created_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "created_at_unix_ms",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

impl ComponentInstanceCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.catalog.validate()?;
        validate_namespace("component_id", &self.component_id)
    }
}

impl ComponentInstanceCreateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.dependencies.validate()?;
        match (self.status, &self.instance) {
            (ComponentInstanceCreateStatus::BlockedDependency, None)
                if !self.dependencies.ready => {}
            (ComponentInstanceCreateStatus::BlockedDependency, Some(instance))
                if !self.dependencies.ready
                    && instance.state == ComponentInstanceState::BlockedDependency =>
            {
                instance.validate()?;
            }
            (
                ComponentInstanceCreateStatus::Created | ComponentInstanceCreateStatus::Existing,
                Some(instance),
            ) if self.dependencies.ready => instance.validate()?,
            _ => {
                return Err(ContractValidationError::new(
                    "status",
                    "is inconsistent with instance and dependency readiness",
                ));
            }
        }
        Ok(())
    }
}

impl ComponentInstanceListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self
            .instances
            .windows(2)
            .any(|pair| pair[0].instance_id >= pair[1].instance_id)
        {
            return Err(ContractValidationError::new(
                "instances",
                "must be sorted and unique",
            ));
        }
        for instance in &self.instances {
            instance.validate()?;
        }
        Ok(())
    }
}

impl ComponentInstanceControlRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("instance_id", &self.instance_id)?;
        if self.expected_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

impl ComponentInstanceControlResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.instance.validate()?;
        for binding in &self.released_bindings {
            binding.validate()?;
        }
        Ok(())
    }
}

impl ComponentInstanceMetadataUpdateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("instance_id", &self.instance_id)?;
        if self.expected_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be greater than zero",
            ));
        }
        validate_requested_instance_label(self.instance_label.as_deref())
    }
}

impl ComponentInstanceMetadataUpdateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.instance.validate()
    }
}

impl ComponentInstanceStatusGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("instance_id", &self.instance_id)
    }
}

impl ComponentInstanceStatusPublishRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("instance_id", &self.instance_id)?;
        if self.expected_runtime_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_runtime_revision",
                "must be greater than zero",
            ));
        }
        self.status.validate()
    }
}

impl ComponentViewBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("binding_id", &self.binding_id)?;
        validate_identifier("instance_id", &self.instance_id)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_text("component_version", &self.component_version, 32)?;
        validate_text("title", &self.title, 128)?;
        validate_namespace("view_id", &self.view_id)?;
        if !self
            .view_id
            .starts_with(&format!("{}.view.", self.component_id))
        {
            return Err(ContractValidationError::new(
                "view_id",
                "must belong to the bound component",
            ));
        }
        self.render_target.validate(self.trust_level)?;
        self.geometry.validate()?;
        validate_identifier("desktop_session_id", &self.desktop_session_id)?;
        validate_namespace("logical_desktop_id", &self.logical_desktop_id)?;
        validate_namespace("viewport_style_id", &self.viewport_style_id)?;
        validate_namespace("style_profile_ref", &self.style_profile_ref)?;
        validate_namespace_list("effect_ids", &self.effect_ids)?;
        if self.revision == 0 {
            return Err(ContractValidationError::new(
                "revision",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

impl ComponentViewActivateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("instance_id", &self.instance_id)?;
        validate_namespace("view_id", &self.view_id)?;
        validate_namespace("logical_desktop_id", &self.logical_desktop_id)?;
        validate_namespace("viewport_style_id", &self.viewport_style_id)?;
        if self.expected_instance_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_instance_revision",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

impl ComponentViewReleaseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("binding_id", &self.binding_id)?;
        if self.expected_binding_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_binding_revision",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

impl ComponentCatalogSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.catalog.validate()?;
        if self
            .components
            .windows(2)
            .any(|pair| pair[0].component_id >= pair[1].component_id)
        {
            return Err(ContractValidationError::new(
                "components",
                "must be sorted and unique",
            ));
        }
        for component in &self.components {
            component.validate()?;
        }
        Ok(())
    }
}

impl ComponentSummary {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("component_id", &self.component_id)?;
        validate_text("component_version", &self.component_version, 32)?;
        validate_text("display_name", &self.display_name, 128)?;
        validate_text("summary", &self.summary, 512)?;
        validate_namespace("icon_ref", &self.icon_ref)?;
        validate_namespace("provider_id", &self.provider_id)?;
        validate_namespace_list("view_ids", &self.view_ids)?;
        if self.views.len() != self.view_ids.len()
            || self
                .views
                .windows(2)
                .any(|pair| pair[0].view_id >= pair[1].view_id)
        {
            return Err(ContractValidationError::new(
                "views",
                "must be sorted, unique, and cover every declared view",
            ));
        }
        for (view_id, view) in self.view_ids.iter().zip(&self.views) {
            if view_id != &view.view_id {
                return Err(ContractValidationError::new(
                    "views",
                    "must exactly cover view_ids in the same order",
                ));
            }
            view.validate(&self.component_id)?;
        }
        if self.views.iter().enumerate().any(|(index, view)| {
            self.views[..index].iter().any(|candidate| {
                candidate.surface_id == view.surface_id && candidate.kind == view.kind
            })
        }) {
            return Err(ContractValidationError::new(
                "views",
                "a surface may declare each view kind at most once",
            ));
        }
        validate_namespace("default_view_id", &self.default_view_id)?;
        if !self.view_ids.contains(&self.default_view_id) {
            return Err(ContractValidationError::new(
                "default_view_id",
                "must reference a declared view",
            ));
        }
        validate_namespace("default_viewport_style_id", &self.default_viewport_style_id)?;
        if self.viewport_styles.is_empty()
            || !self
                .viewport_styles
                .iter()
                .any(|style| style.viewport_style_id == self.default_viewport_style_id)
        {
            return Err(ContractValidationError::new(
                "default_viewport_style_id",
                "must reference a declared viewport style",
            ));
        }
        if self
            .viewport_styles
            .windows(2)
            .any(|pair| pair[0].viewport_style_id >= pair[1].viewport_style_id)
        {
            return Err(ContractValidationError::new(
                "viewport_styles",
                "must be sorted and unique",
            ));
        }
        for style in &self.viewport_styles {
            style.validate(&self.component_id, &self.view_ids)?;
        }
        for view in &self.views {
            let style = self
                .viewport_styles
                .iter()
                .find(|style| style.viewport_style_id == view.default_viewport_style_id)
                .ok_or_else(|| {
                    ContractValidationError::new(
                        "views.default_viewport_style_id",
                        "must reference a declared viewport style",
                    )
                })?;
            if !style.supported_view_ids.contains(&view.view_id) {
                return Err(ContractValidationError::new(
                    "views.default_viewport_style_id",
                    "must support its view",
                ));
            }
        }
        let default_view = self
            .views
            .iter()
            .find(|view| view.view_id == self.default_view_id)
            .expect("view coverage was validated above");
        if default_view.default_viewport_style_id != self.default_viewport_style_id {
            return Err(ContractValidationError::new(
                "default_viewport_style_id",
                "must equal the default declared for default_view_id",
            ));
        }
        Ok(())
    }
}

impl ComponentViewSummary {
    fn validate(&self, component_id: &str) -> Result<(), ContractValidationError> {
        validate_namespace("views.view_id", &self.view_id)?;
        if !self.view_id.starts_with(&format!("{component_id}.view.")) {
            return Err(ContractValidationError::new(
                "views.view_id",
                "must belong to the component",
            ));
        }
        validate_namespace("views.surface_id", &self.surface_id)?;
        if !self
            .surface_id
            .starts_with(&format!("{component_id}.surface."))
        {
            return Err(ContractValidationError::new(
                "views.surface_id",
                "must belong to the component",
            ));
        }
        validate_namespace(
            "views.default_viewport_style_id",
            &self.default_viewport_style_id,
        )?;
        if !self
            .default_viewport_style_id
            .starts_with(&format!("{component_id}.style."))
        {
            return Err(ContractValidationError::new(
                "views.default_viewport_style_id",
                "must belong to the component",
            ));
        }
        Ok(())
    }
}

impl ComponentViewportStyleSummary {
    pub fn validate(
        &self,
        component_id: &str,
        declared_view_ids: &[String],
    ) -> Result<(), ContractValidationError> {
        validate_namespace("viewport_style_id", &self.viewport_style_id)?;
        if !self
            .viewport_style_id
            .starts_with(&format!("{component_id}.style."))
        {
            return Err(ContractValidationError::new(
                "viewport_style_id",
                "must belong to the component",
            ));
        }
        validate_text("display_name", &self.display_name, 128)?;
        validate_text("purpose", &self.purpose, 256)?;
        validate_namespace_list("supported_view_ids", &self.supported_view_ids)?;
        if self.supported_view_ids.is_empty()
            || self
                .supported_view_ids
                .iter()
                .any(|view_id| !declared_view_ids.contains(view_id))
        {
            return Err(ContractValidationError::new(
                "supported_view_ids",
                "must be a non-empty subset of declared views",
            ));
        }
        self.geometry.validate()?;
        validate_namespace("style_profile_ref", &self.style_profile_ref)?;
        validate_namespace_list("effect_ids", &self.effect_ids)
    }
}

impl ComponentPackageTarget {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("component_id", &self.component_id)?;
        validate_text(
            "component_version_requirement",
            &self.component_version_requirement,
            64,
        )?;
        if let Some(view_id) = &self.view_id {
            validate_namespace("view_id", view_id)?;
            if !view_id.starts_with(&format!("{}.view.", self.component_id)) {
                return Err(ContractValidationError::new(
                    "view_id",
                    "must belong to the target component",
                ));
            }
        }
        Ok(())
    }
}

impl ComponentPackageFile {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_package_path("path", &self.path)?;
        if self.content.len() > COMPONENT_PACKAGE_MAX_FILE_BYTES {
            return Err(ContractValidationError::new("content", "is too large"));
        }
        Ok(())
    }
}

impl ComponentPackageDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != COMPONENT_PACKAGE_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_identifier("package_id", &self.package_id)?;
        self.target.validate()?;
        if self.files.is_empty() || self.files.len() > COMPONENT_PACKAGE_MAX_FILES {
            return Err(ContractValidationError::new(
                "files",
                "must contain a bounded non-empty list",
            ));
        }
        if self
            .files
            .windows(2)
            .any(|pair| pair[0].path >= pair[1].path)
        {
            return Err(ContractValidationError::new(
                "files",
                "must be sorted and unique",
            ));
        }
        for file in &self.files {
            file.validate()?;
        }
        validate_lower_hex("package_hash", &self.package_hash, 64)
    }
}

impl ComponentViewStylePackage {
    pub fn validate_against_component(
        &self,
        component: &ComponentManifest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        component.validate_shape()?;
        if self.target.component_id != component.component_id {
            return Err(ContractValidationError::new(
                "target.component_id",
                "must match the target component",
            ));
        }
        let Some(view_id) = &self.target.view_id else {
            return Err(ContractValidationError::new(
                "target.view_id",
                "is required for view style packages",
            ));
        };
        if !component.views.iter().any(|view| &view.view_id == view_id) {
            return Err(ContractValidationError::new(
                "target.view_id",
                "must reference an existing component view",
            ));
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != COMPONENT_PACKAGE_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_identifier("package_id", &self.package_id)?;
        self.target.validate()?;
        validate_text("display_name", &self.display_name, 128)?;
        self.geometry.validate()?;
        validate_namespace("style_profile_ref", &self.style_profile_ref)?;
        validate_namespace_list("effect_ids", &self.effect_ids)
    }
}

impl ComponentPackageUploadDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != COMPONENT_PACKAGE_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_identifier("package_id", &self.package_id)?;
        validate_identifier("repository_id", &self.repository_id)?;
        self.target.validate()?;
        validate_lower_hex("zip_sha256", &self.zip_sha256, 64)?;
        if self.zip_size_bytes == 0 {
            return Err(ContractValidationError::new(
                "zip_size_bytes",
                "must be non-zero",
            ));
        }
        if !self.requires_llm_review || !self.requires_user_confirmation {
            return Err(ContractValidationError::new(
                "upload",
                "must require LLM review and user confirmation",
            ));
        }
        Ok(())
    }
}

impl ComponentManifest {
    pub fn validate_shape(&self) -> Result<(), ContractValidationError> {
        if self.manifest_version != COMPONENT_MANIFEST_VERSION {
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
        if matches!(
            self.instance_policy,
            ComponentInstancePolicy::Limited { max_instances: 0 }
        ) {
            return Err(ContractValidationError::new(
                "instance_policy.max_instances",
                "must be greater than zero",
            ));
        }
        if self.workspace_applicability == ComponentWorkspaceApplicability::AdminOnly
            && self.temporary_identity_allowed
        {
            return Err(ContractValidationError::new(
                "temporary_identity_allowed",
                "admin-only components cannot allow temporary identities",
            ));
        }
        if self.dependencies.windows(2).any(|pair| {
            (pair[0].kind, pair[0].dependency_id.as_str())
                >= (pair[1].kind, pair[1].dependency_id.as_str())
        }) {
            return Err(ContractValidationError::new(
                "dependencies",
                "must be sorted and unique",
            ));
        }
        for dependency in &self.dependencies {
            dependency.validate_shape()?;
        }
        let declared_tool_slices = self
            .dependencies
            .iter()
            .filter(|dependency| dependency.kind == ComponentDependencyKind::StandardTool)
            .flat_map(ComponentDependency::declared_feature_slices)
            .collect::<BTreeSet<_>>();
        if self.views.is_empty() {
            return Err(ContractValidationError::new("views", "must not be empty"));
        }
        if self
            .views
            .windows(2)
            .any(|pair| pair[0].view_id >= pair[1].view_id)
        {
            return Err(ContractValidationError::new(
                "views",
                "must be sorted and unique",
            ));
        }
        for view in &self.views {
            view.validate_shape(&self.component_id, self.trust_level)?;
            if view
                .tool_feature_slices
                .iter()
                .any(|slice| !declared_tool_slices.contains(slice.as_str()))
            {
                return Err(ContractValidationError::new(
                    "tool_feature_slices",
                    "view slices must be declared by component tool dependencies",
                ));
            }
        }
        if let Some(migration_ref) = &self.migration_ref {
            validate_namespace("migration_ref", migration_ref)?;
        }
        validate_namespace_list("resource_refs", &self.resource_refs)
    }
}

impl ComponentDependency {
    /// Declared authority includes optional slices; availability still comes from the host.
    pub fn declared_feature_slices(&self) -> impl Iterator<Item = &str> {
        self.feature_slices
            .iter()
            .chain(&self.optional_feature_slices)
            .map(String::as_str)
    }

    fn validate_shape(&self) -> Result<(), ContractValidationError> {
        validate_namespace("dependency_id", &self.dependency_id)?;
        validate_text("version_requirement", &self.version_requirement, 128)?;
        validate_namespace_list("feature_slices", &self.feature_slices)?;
        validate_namespace_list("optional_feature_slices", &self.optional_feature_slices)?;
        if self.kind != ComponentDependencyKind::StandardTool
            && !self.optional_feature_slices.is_empty()
        {
            return Err(ContractValidationError::new(
                "optional_feature_slices",
                "are only supported for standard tool dependencies",
            ));
        }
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

impl ComponentViewDefinition {
    fn validate_shape(
        &self,
        component_id: &str,
        trust_level: ComponentTrustLevel,
    ) -> Result<(), ContractValidationError> {
        validate_namespace("view_id", &self.view_id)?;
        if !self.view_id.starts_with(&format!("{component_id}.view.")) {
            return Err(ContractValidationError::new(
                "view_id",
                "must be namespaced below the component view namespace",
            ));
        }
        validate_text(
            "component_version_requirement",
            &self.component_version_requirement,
            128,
        )?;
        self.geometry.validate()?;
        self.render_target.validate(trust_level)?;
        validate_namespace_list("tool_feature_slices", &self.tool_feature_slices)?;
        validate_namespace_list("visible_fields", &self.visible_fields)?;
        validate_namespace_list("submit_commands", &self.submit_commands)?;
        validate_namespace("style_profile_ref", &self.style_profile_ref)?;
        validate_namespace_list("effect_ids", &self.effect_ids)?;
        if self
            .activity_projection
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err(ContractValidationError::new(
                "activity_projection",
                "must be sorted and unique",
            ));
        }
        validate_namespace_list("extension_slot_ids", &self.extension_slot_ids)
    }
}

impl ComponentRenderTarget {
    pub(crate) fn validate(
        &self,
        trust_level: ComponentTrustLevel,
    ) -> Result<(), ContractValidationError> {
        match (trust_level, self) {
            (ComponentTrustLevel::System, Self::HostBuiltin { renderer_id }) => {
                validate_namespace("renderer_id", renderer_id)
            }
            (
                ComponentTrustLevel::TrustedLocal,
                Self::TrustedLocalBundle {
                    bundle_id,
                    export_id,
                },
            ) => {
                validate_namespace("bundle_id", bundle_id)?;
                validate_identifier("export_id", export_id)
            }
            (ComponentTrustLevel::Declarative, Self::Declarative { schema_id }) => {
                validate_namespace("schema_id", schema_id)
            }
            _ => Err(ContractValidationError::new(
                "render_target",
                "does not match the component trust level",
            )),
        }
    }
}

impl ComponentViewGeometry {
    pub(crate) fn validate(&self) -> Result<(), ContractValidationError> {
        if self.min_width < 240
            || self.min_height < 160
            || self.default_width < self.min_width
            || self.default_height < self.min_height
            || self
                .max_width
                .is_some_and(|maximum| maximum < self.default_width)
            || self
                .max_height
                .is_some_and(|maximum| maximum < self.default_height)
        {
            return Err(ContractValidationError::new(
                "geometry",
                "contains inconsistent Windows desktop dimensions",
            ));
        }
        if !self.resizable
            && (self
                .max_width
                .is_some_and(|value| value != self.default_width)
                || self
                    .max_height
                    .is_some_and(|value| value != self.default_height))
        {
            return Err(ContractValidationError::new(
                "geometry",
                "fixed views cannot declare a different maximum size",
            ));
        }
        Ok(())
    }
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > maximum {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded non-blank text",
        ));
    }
    Ok(())
}

fn validate_stored_instance_label(value: Option<&str>) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_empty()
        || value.trim() != value
        || value.chars().count() > COMPONENT_INSTANCE_LABEL_MAX_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "instance_label",
            "must be trimmed non-control text of at most 96 characters",
        ));
    }
    Ok(())
}

fn validate_requested_instance_label(value: Option<&str>) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.trim().chars().count() > COMPONENT_INSTANCE_LABEL_MAX_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "instance_label",
            "must normalize to at most 96 non-control characters",
        ));
    }
    Ok(())
}

fn validate_package_path(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if value.starts_with('/')
        || value.contains('\\')
        || value
            .split('/')
            .any(|segment| segment == ".." || segment.is_empty())
    {
        return Err(ContractValidationError::new(
            field,
            "must be a relative POSIX path",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            field,
            "must contain lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_namespace_list(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    for value in values {
        validate_namespace(field, value)?;
    }
    if values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(ContractValidationError::new(
            field,
            "must be sorted and unique",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> ComponentManifest {
        ComponentManifest {
            task_types: Vec::new(),
            manifest_version: COMPONENT_MANIFEST_VERSION,
            component_id: "example.notes".to_owned(),
            component_version: "1.2.0".to_owned(),
            display_name: "Notes".to_owned(),
            summary: "A declarative notes component.".to_owned(),
            icon_ref: "icon.notes".to_owned(),
            provider_id: "provider.example".to_owned(),
            trust_level: ComponentTrustLevel::Declarative,
            instance_policy: ComponentInstancePolicy::Multi,
            instance_scope: ComponentInstanceScope::Workspace,
            workspace_applicability: ComponentWorkspaceApplicability::Universal,
            service_mode: ComponentServiceMode::LocalOnly,
            temporary_identity_allowed: true,
            dependencies: vec![ComponentDependency {
                kind: ComponentDependencyKind::StandardTool,
                dependency_id: "yichen.text_editor".to_owned(),
                version_requirement: ">=1.0, <2.0".to_owned(),
                requirement: ComponentDependencyRequirement::Required,
                feature_slices: vec!["text.markdown".to_owned()],
                optional_feature_slices: Vec::new(),
            }],
            views: vec![ComponentViewDefinition {
                view_id: "example.notes.view.editor".to_owned(),
                component_version_requirement: "^1.2".to_owned(),
                kind: ComponentViewKind::Window,
                geometry: ComponentViewGeometry {
                    min_width: 320,
                    min_height: 240,
                    default_width: 720,
                    default_height: 540,
                    max_width: None,
                    max_height: None,
                    resizable: true,
                },
                render_target: ComponentRenderTarget::Declarative {
                    schema_id: "schema.notes_editor".to_owned(),
                },
                tool_feature_slices: vec!["text.markdown".to_owned()],
                visible_fields: vec!["notes.title".to_owned()],
                submit_commands: vec!["notes.save".to_owned()],
                style_profile_ref: "style.component_default".to_owned(),
                background_policy: ComponentBackgroundPolicy::UserImageAllowed,
                effect_ids: vec!["effect.fade".to_owned()],
                activity_projection: vec![
                    ComponentActivityProjectionField::Workspace,
                    ComponentActivityProjectionField::Component,
                    ComponentActivityProjectionField::Instance,
                    ComponentActivityProjectionField::View,
                    ComponentActivityProjectionField::CommittedTitle,
                ],
                extension_slot_ids: vec!["slot.notes_toolbar".to_owned()],
            }],
            migration_ref: None,
            resource_refs: vec!["resource.notes_locale".to_owned()],
        }
    }

    #[test]
    fn valid_manifest_has_controlled_render_and_dependency_shapes() {
        assert!(manifest().validate_shape().is_ok());
    }

    #[test]
    fn workspace_service_export_requires_an_explicit_manifest_opt_in() {
        let local = manifest();
        assert_eq!(local.service_mode, ComponentServiceMode::LocalOnly);
        let mut legacy = serde_json::to_value(&local).expect("legacy json");
        legacy
            .as_object_mut()
            .expect("manifest object")
            .remove("service_mode");
        assert_eq!(
            serde_json::from_value::<ComponentManifest>(legacy)
                .expect("legacy manifest")
                .service_mode,
            ComponentServiceMode::LocalOnly
        );
        let mut exported = local;
        exported.service_mode = ComponentServiceMode::WorkspaceService;
        exported.validate_shape().expect("exportable component");
        assert_eq!(
            serde_json::to_value(exported).expect("json")["service_mode"],
            "workspace_service"
        );
    }

    #[test]
    fn trust_level_cannot_select_a_more_powerful_render_target() {
        let mut value = manifest();
        value.views[0].render_target = ComponentRenderTarget::TrustedLocalBundle {
            bundle_id: "bundle.notes".to_owned(),
            export_id: "render".to_owned(),
        };
        assert!(value.validate_shape().is_err());
    }

    #[test]
    fn view_cannot_expand_component_tool_feature_slices() {
        let mut value = manifest();
        value.views[0].tool_feature_slices = vec!["text.admin".to_owned()];
        assert!(value.validate_shape().is_err());
    }

    #[test]
    fn optional_tool_slices_extend_declarations_without_changing_legacy_wire_shape() {
        let dependency = manifest().dependencies.remove(0);
        let legacy = r#"{"kind":"standard_tool","dependency_id":"yichen.text_editor","version_requirement":">=1.0, <2.0","requirement":"required","feature_slices":["text.markdown"]}"#;
        assert_eq!(serde_json::to_string(&dependency).expect("serialize"), legacy);
        assert_eq!(
            serde_json::from_str::<ComponentDependency>(legacy).expect("legacy dependency"),
            dependency
        );
        let mut explicit_empty = serde_json::from_str::<serde_json::Value>(legacy).expect("json");
        explicit_empty["optional_feature_slices"] = serde_json::json!([]);
        assert_eq!(
            serde_json::from_value::<ComponentDependency>(explicit_empty).expect("empty optional"),
            dependency
        );

        let mut value = manifest();
        value.dependencies[0].optional_feature_slices = vec!["text.table".to_owned()];
        value.views[0].tool_feature_slices.push("text.table".to_owned());
        value.validate_shape().expect("optional declaration is valid");
        assert_eq!(
            value.dependencies[0]
                .declared_feature_slices()
                .collect::<Vec<_>>(),
            vec!["text.markdown", "text.table"]
        );
        assert_eq!(
            serde_json::to_value(&value.dependencies[0]).expect("serialize")
                ["optional_feature_slices"],
            serde_json::json!(["text.table"])
        );
    }

    #[test]
    fn optional_tool_slices_are_disjoint_sorted_namespaces_and_standard_tool_only() {
        let dependency = manifest().dependencies.remove(0);
        for slices in [
            vec!["text.markdown".to_owned()],
            vec!["text.table".to_owned(), "text.table".to_owned()],
            vec!["text.table".to_owned(), "text.selection".to_owned()],
            vec!["Text.table".to_owned()],
        ] {
            let mut invalid = dependency.clone();
            invalid.optional_feature_slices = slices;
            assert_eq!(
                invalid
                    .validate_shape()
                    .expect_err("invalid optional slices")
                    .field(),
                "optional_feature_slices"
            );
        }
        let mut backend = dependency;
        backend.kind = ComponentDependencyKind::BackendCapability;
        backend.optional_feature_slices = vec!["text.table".to_owned()];
        assert_eq!(
            backend
                .validate_shape()
                .expect_err("no backend extension semantics")
                .field(),
            "optional_feature_slices"
        );
        backend.optional_feature_slices.clear();
        backend.validate_shape().expect("legacy backend shape");
    }

    #[test]
    fn unknown_script_or_url_fields_are_rejected_during_deserialization() {
        let mut value = serde_json::to_value(manifest()).expect("serialize manifest");
        value["script"] = serde_json::json!("powershell.exe");
        assert!(serde_json::from_value::<ComponentManifest>(value).is_err());

        let mut value = serde_json::to_value(manifest()).expect("serialize manifest");
        value["views"][0]["url"] = serde_json::json!("https://example.invalid/code.js");
        assert!(serde_json::from_value::<ComponentManifest>(value).is_err());
    }

    #[test]
    fn create_request_cannot_supply_an_instance_or_scope_identity() {
        let binding = ComponentCatalogBinding {
            generation: 1,
            catalog_hash: "a".repeat(64),
        };
        let mut value = serde_json::json!({
            "catalog": binding,
            "component_id": "example.notes"
        });
        value["instance_id"] = serde_json::json!("client-created");
        assert!(serde_json::from_value::<ComponentInstanceCreateRequest>(value).is_err());

        let mut value = serde_json::json!({
            "catalog": {
                "generation": 1,
                "catalog_hash": "a".repeat(64)
            },
            "component_id": "example.notes"
        });
        value["person_id"] = serde_json::json!("forged-person");
        assert!(serde_json::from_value::<ComponentInstanceCreateRequest>(value).is_err());
    }

    #[test]
    fn instance_label_is_backward_compatible_and_strictly_normalized_in_records() {
        let legacy = serde_json::json!({
            "contract_version": COMPONENT_INSTANCE_CONTRACT_VERSION,
            "instance_id": "instance-01",
            "component_id": "example.notes",
            "component_version": "1.2.0",
            "person_id": "person-01",
            "workspace_id": "workspace-01",
            "desktop_session_id": "desktop-01",
            "state": "active",
            "revision": 1,
            "created_at_unix_ms": 1
        });
        let legacy: ComponentInstanceRecord =
            serde_json::from_value(legacy).expect("legacy record remains readable");
        assert_eq!(legacy.instance_label, None);
        legacy.validate().expect("legacy record validates");

        let mut labeled = legacy.clone();
        labeled.instance_label = Some("日志一".repeat(32));
        labeled.validate().expect("96 Unicode code points");
        labeled.instance_label = Some("日志一".repeat(33));
        assert!(labeled.validate().is_err());
        labeled.instance_label = Some(" untrimmed ".to_owned());
        assert!(labeled.validate().is_err());
        labeled.instance_label = Some("line\nbreak".to_owned());
        assert!(labeled.validate().is_err());
    }

    #[test]
    fn instance_metadata_update_accepts_trimmed_normalization_inputs() {
        let request = ComponentInstanceMetadataUpdateRequest {
            instance_id: "instance-01".to_owned(),
            expected_revision: 4,
            instance_label: Some("  写作日志  ".to_owned()),
        };
        request
            .validate()
            .expect("host normalizes surrounding space");

        let clear = ComponentInstanceMetadataUpdateRequest {
            instance_label: Some("   ".to_owned()),
            ..request.clone()
        };
        clear.validate().expect("blank normalizes to None");

        let too_long = ComponentInstanceMetadataUpdateRequest {
            instance_label: Some("界".repeat(COMPONENT_INSTANCE_LABEL_MAX_CHARS + 1)),
            ..request.clone()
        };
        assert!(too_long.validate().is_err());
        let control = ComponentInstanceMetadataUpdateRequest {
            instance_label: Some("bad\tlabel".to_owned()),
            ..request
        };
        assert!(control.validate().is_err());
    }

    #[test]
    fn view_activation_scope_is_host_bound_and_binding_is_strictly_typed() {
        let mut request = serde_json::json!({
            "instance_id": "instance-01",
            "view_id": "example.notes.view.editor",
            "logical_desktop_id": "desktop.main",
            "viewport_style_id": "example.notes.style.default",
            "expected_instance_revision": 1
        });
        request["desktop_session_id"] = serde_json::json!("forged-desktop");
        assert!(serde_json::from_value::<ComponentViewActivateRequest>(request).is_err());

        let binding = ComponentViewBinding {
            binding_id: "binding-01".to_owned(),
            instance_id: "instance-01".to_owned(),
            component_id: "example.notes".to_owned(),
            component_version: "1.2.0".to_owned(),
            title: "Notes".to_owned(),
            view_id: "example.notes.view.editor".to_owned(),
            view_kind: ComponentViewKind::Window,
            trust_level: ComponentTrustLevel::Declarative,
            render_target: ComponentRenderTarget::Declarative {
                schema_id: "schema.notes_editor".to_owned(),
            },
            geometry: manifest().views[0].geometry.clone(),
            desktop_session_id: "desktop-01".to_owned(),
            logical_desktop_id: "desktop.main".to_owned(),
            viewport_style_id: "example.notes.style.default".to_owned(),
            style_profile_ref: "style.component_default".to_owned(),
            background_policy: ComponentBackgroundPolicy::None,
            effect_ids: Vec::new(),
            state: ComponentViewBindingState::Active,
            revision: 1,
        };
        assert!(binding.validate().is_ok());
    }

    #[test]
    fn component_view_style_package_cannot_expand_permissions() {
        let style = ComponentViewStylePackage {
            contract_version: COMPONENT_PACKAGE_CONTRACT_VERSION,
            package_id: "pkg.example_notes_style".to_owned(),
            target: ComponentPackageTarget {
                component_id: "example.notes".to_owned(),
                component_version_requirement: "^1.2".to_owned(),
                view_id: Some("example.notes.view.editor".to_owned()),
            },
            display_name: "Compact Notes".to_owned(),
            geometry: manifest().views[0].geometry.clone(),
            style_profile_ref: "style.compact_notes".to_owned(),
            background_policy: ComponentBackgroundPolicy::UserImageAllowed,
            effect_ids: vec!["effect.fade".to_owned()],
        };
        style
            .validate_against_component(&manifest())
            .expect("valid style package");

        let mut value = serde_json::to_value(style).expect("style json");
        value["tool_feature_slices"] = serde_json::json!(["text.admin"]);
        assert!(serde_json::from_value::<ComponentViewStylePackage>(value).is_err());
    }

    #[test]
    fn component_package_upload_requires_review_and_confirmation() {
        let draft = ComponentPackageUploadDraft {
            contract_version: COMPONENT_PACKAGE_CONTRACT_VERSION,
            package_id: "pkg.example_notes".to_owned(),
            repository_id: "official.default".to_owned(),
            package_kind: ComponentPackageKind::Component,
            target: ComponentPackageTarget {
                component_id: "example.notes".to_owned(),
                component_version_requirement: "=1.2.0".to_owned(),
                view_id: None,
            },
            zip_sha256: "a".repeat(64),
            zip_size_bytes: 512,
            requires_llm_review: true,
            requires_user_confirmation: true,
        };
        draft.validate().expect("valid upload draft");
    }
}
