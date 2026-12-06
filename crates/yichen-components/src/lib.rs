#![forbid(unsafe_code)]

mod authoring;
mod instance;
mod package;
mod registry;
mod runtime_package;
mod status;
#[cfg(any(test, feature = "legacy-test-fixtures"))]
mod test_fixtures;
mod tools;
mod view_binding;

use std::fmt;

use semver::{Version, VersionReq};
use yichen_contracts::{ComponentDependency, ComponentManifest};

#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub use authoring::system_journal_author_manifest;
pub use authoring::{
    ComponentAuthorCatalog, ComponentAuthoringError, compile_author_manifest,
    embedded_author_manifests,
};
pub use status::{
    ComponentStatusProjectionError, ComponentStatusProjectionErrorKind,
    normalize_author_component_status, validate_author_component_status,
    validate_author_component_status_with_schema,
};
pub use yichen_contracts::NormalizedAuthorComponentStatus;

#[must_use]
#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub fn system_journal_manifest() -> ComponentManifest {
    compile_author_manifest(&system_journal_author_manifest())
        .expect("the embedded journal component manifest must compile")
}

pub use instance::{
    COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE, COMPONENT_NETWORK_INSTANCE_IDLE_TTL_MS,
    COMPONENT_NETWORK_INSTANCE_LIMIT, COMPONENT_NETWORK_INSTANCE_LIMIT_PER_CLIENT_SESSION,
    COMPONENT_NETWORK_INSTANCE_LIMIT_PER_DEVICE, ComponentDependencyInventory,
    ComponentInstanceManager, ComponentInstanceManagerError, ComponentInstanceManagerErrorKind,
    ComponentInstancePersistenceRecord, ComponentInstancePersonSnapshot,
    ComponentInstanceRestoreRejection, ComponentInstanceRestoreRejectionReason,
    ComponentInstanceRestoreReport, NetworkComponentInstanceOperation,
    NetworkComponentInstanceOwner, TrustedComponentInstanceContext,
};
pub use package::{
    ComponentAuthorPackageFile, ComponentAuthorPackageFileRole, ComponentPackageBuilder,
    ComponentPackageError,
};
pub use registry::{
    ComponentRegistrationCandidate, ComponentRegistrationSource, ComponentRegistry,
    ComponentRegistryError, ComponentRegistryErrorKind, ComponentRegistryReloadOutcome,
    RegisteredComponent,
};
pub use runtime_package::{
    ComponentRuntimePackageError, ComponentRuntimePackageErrorKind, ComponentRuntimePackageMember,
    VerifiedComponentRuntimePackage, validate_component_runtime_package,
};
pub use tools::{
    COMPONENT_CONTENT_PATCH_STATUS_TOOL_ID, COMPONENT_CONTENT_RUNTIME_TOOLS_PACKAGE_ID,
    COMPONENT_INSTANCE_LIST_TOOL_ID, COMPONENT_INSTANCE_STATUS_TOOL_ID,
    COMPONENT_INSTANCE_TOOLS_PACKAGE_ID, ComponentContentToolRuntimeBinding,
    ComponentToolCatalogError, component_content_runtime_tool_package,
    component_content_tool_packages, component_content_tool_runtime_bindings,
    component_runtime_tool_package, component_tool_packages,
};
#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub use tools::{
    JOURNAL_CONTENT_INSPECT_TOOL_ID, JOURNAL_CONTENT_PATCH_TOOL_ID,
    JOURNAL_CONTENT_TOOLS_PACKAGE_ID, journal_content_tool_package,
};
pub use tools::{
    content_tool_packages_from_sources as component_content_tool_packages_from_sources,
    runtime_bindings_from_manifests as component_content_tool_runtime_bindings_from_manifests,
};
pub use view_binding::{
    ComponentViewBindingError, ComponentViewBindingErrorKind, ComponentViewBindingManager,
    TrustedComponentViewContext,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentManifestErrorKind {
    InvalidShape,
    InvalidComponentVersion,
    InvalidDependencyVersionRequirement,
    InvalidViewVersionRequirement,
    IncompatibleViewVersion,
}

pub struct ComponentManifestError {
    kind: ComponentManifestErrorKind,
}

impl ComponentManifestError {
    const fn new(kind: ComponentManifestErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ComponentManifestErrorKind {
        self.kind
    }
}

impl fmt::Debug for ComponentManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComponentManifestError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ComponentManifestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen component manifest error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ComponentManifestError {}

pub fn validate_manifest(manifest: &ComponentManifest) -> Result<(), ComponentManifestError> {
    manifest
        .validate_shape()
        .map_err(|_| ComponentManifestError::new(ComponentManifestErrorKind::InvalidShape))?;
    let component_version = Version::parse(&manifest.component_version).map_err(|_| {
        ComponentManifestError::new(ComponentManifestErrorKind::InvalidComponentVersion)
    })?;
    for dependency in &manifest.dependencies {
        parse_dependency_requirement(dependency)?;
    }
    for view in &manifest.views {
        let requirement = VersionReq::parse(&view.component_version_requirement).map_err(|_| {
            ComponentManifestError::new(ComponentManifestErrorKind::InvalidViewVersionRequirement)
        })?;
        if !requirement.matches(&component_version) {
            return Err(ComponentManifestError::new(
                ComponentManifestErrorKind::IncompatibleViewVersion,
            ));
        }
    }
    Ok(())
}

pub fn dependency_accepts_version(
    dependency: &ComponentDependency,
    installed_version: &str,
) -> Result<bool, ComponentManifestError> {
    let requirement = parse_dependency_requirement(dependency)?;
    let version = Version::parse(installed_version).map_err(|_| {
        ComponentManifestError::new(ComponentManifestErrorKind::InvalidComponentVersion)
    })?;
    Ok(requirement.matches(&version))
}

fn parse_dependency_requirement(
    dependency: &ComponentDependency,
) -> Result<VersionReq, ComponentManifestError> {
    VersionReq::parse(&dependency.version_requirement).map_err(|_| {
        ComponentManifestError::new(ComponentManifestErrorKind::InvalidDependencyVersionRequirement)
    })
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        COMPONENT_MANIFEST_VERSION, ComponentActivityProjectionField, ComponentBackgroundPolicy,
        ComponentDependencyKind, ComponentDependencyRequirement, ComponentInstancePolicy,
        ComponentInstanceScope, ComponentRenderTarget, ComponentTrustLevel,
        ComponentViewDefinition, ComponentViewGeometry, ComponentViewKind,
        ComponentWorkspaceApplicability,
    };

    use super::*;

    fn manifest() -> ComponentManifest {
        ComponentManifest {
            task_types: Vec::new(),
            manifest_version: COMPONENT_MANIFEST_VERSION,
            component_id: "example.journal".to_owned(),
            component_version: "1.4.2".to_owned(),
            display_name: "Journal".to_owned(),
            summary: "Journal component contract fixture.".to_owned(),
            icon_ref: "icon.journal".to_owned(),
            provider_id: "provider.example".to_owned(),
            trust_level: ComponentTrustLevel::System,
            instance_policy: ComponentInstancePolicy::Limited { max_instances: 4 },
            instance_scope: ComponentInstanceScope::Person,
            workspace_applicability: ComponentWorkspaceApplicability::PersonalOnly,
            service_mode: yichen_contracts::ComponentServiceMode::LocalOnly,
            temporary_identity_allowed: false,
            dependencies: vec![ComponentDependency {
                kind: ComponentDependencyKind::StandardTool,
                dependency_id: "yichen.text_editor".to_owned(),
                version_requirement: ">=1.2, <2.0".to_owned(),
                requirement: ComponentDependencyRequirement::Required,
                feature_slices: vec!["text.markdown".to_owned()],
                optional_feature_slices: Vec::new(),
            }],
            views: vec![ComponentViewDefinition {
                view_id: "example.journal.view.editor".to_owned(),
                component_version_requirement: ">=1.4, <2.0".to_owned(),
                kind: ComponentViewKind::Window,
                geometry: ComponentViewGeometry {
                    min_width: 320,
                    min_height: 240,
                    default_width: 760,
                    default_height: 560,
                    max_width: None,
                    max_height: None,
                    resizable: true,
                },
                render_target: ComponentRenderTarget::HostBuiltin {
                    renderer_id: "renderer.journal".to_owned(),
                },
                tool_feature_slices: vec!["text.markdown".to_owned()],
                visible_fields: vec!["journal.title".to_owned()],
                submit_commands: vec!["journal.save".to_owned()],
                style_profile_ref: "style.component_default".to_owned(),
                background_policy: ComponentBackgroundPolicy::UserImageAllowed,
                effect_ids: vec!["effect.fade".to_owned()],
                activity_projection: vec![
                    ComponentActivityProjectionField::Workspace,
                    ComponentActivityProjectionField::Component,
                ],
                extension_slot_ids: Vec::new(),
            }],
            migration_ref: Some("migration.journal".to_owned()),
            resource_refs: Vec::new(),
        }
    }

    #[test]
    fn manifest_and_view_ranges_are_parsed_by_semver() {
        assert!(validate_manifest(&manifest()).is_ok());
        assert!(
            dependency_accepts_version(&manifest().dependencies[0], "1.9.0").expect("valid range")
        );
        assert!(
            !dependency_accepts_version(&manifest().dependencies[0], "2.0.0").expect("valid range")
        );
    }

    #[test]
    fn malformed_or_incompatible_ranges_fail_closed() {
        let mut invalid_dependency = manifest();
        invalid_dependency.dependencies[0].version_requirement = "latest".to_owned();
        assert_eq!(
            validate_manifest(&invalid_dependency)
                .expect_err("invalid dependency range")
                .kind(),
            ComponentManifestErrorKind::InvalidDependencyVersionRequirement
        );

        let mut incompatible_view = manifest();
        incompatible_view.views[0].component_version_requirement = ">=2.0".to_owned();
        assert_eq!(
            validate_manifest(&incompatible_view)
                .expect_err("incompatible view")
                .kind(),
            ComponentManifestErrorKind::IncompatibleViewVersion
        );
    }

    #[test]
    fn system_journal_manifest_reuses_complete_tools_and_has_bounded_instances() {
        let manifest = system_journal_manifest();
        assert!(validate_manifest(&manifest).is_ok());
        assert_eq!(
            manifest.instance_policy,
            ComponentInstancePolicy::Limited { max_instances: 8 }
        );
        assert_eq!(manifest.component_id, "yichen.journal");
        assert_eq!(manifest.dependencies.len(), 3);
        assert!(
            manifest
                .dependencies
                .iter()
                .any(|dependency| dependency.dependency_id == "yichen.text_editor")
        );
        assert!(
            manifest
                .dependencies
                .iter()
                .all(|dependency| dependency.dependency_id != "yichen.operation_feedback")
        );
        assert!(manifest.views.iter().all(|view| matches!(
            view.render_target,
            ComponentRenderTarget::HostBuiltin { .. }
        )));
    }
}
