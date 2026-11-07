use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ComponentCatalogBinding, ComponentCatalogSnapshot, ComponentManifest, ComponentRenderTarget,
    ComponentSummary, ComponentTrustLevel, ComponentViewSummary, ComponentViewportStyleSummary,
};

use crate::validate_manifest;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ComponentRegistrationSource {
    SystemRelease {
        release_id: String,
        provider_id: String,
    },
    TrustedLocal {
        installation_id: String,
        provider_id: String,
        package_hash: String,
        bundle_id: String,
    },
    DeclarativeLocal {
        installation_id: String,
        provider_id: String,
        package_hash: String,
        schema_id: String,
    },
    RemoteWorkspace {
        workspace_id: String,
        provider_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentRegistrationCandidate {
    pub manifest: ComponentManifest,
    pub source: ComponentRegistrationSource,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredComponent {
    pub manifest: ComponentManifest,
    pub source: ComponentRegistrationSource,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentRegistryReloadOutcome {
    Unchanged,
    Replaced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentRegistryErrorKind {
    InvalidCandidate,
    DuplicateComponent,
    RemoteSourceRejected,
    TrustMismatch,
    RenderTargetMismatch,
    SystemComponentInvalid,
    SystemComponentRemoval,
    OwnershipChanged,
    CatalogStale,
    ComponentUnknown,
    GenerationExhausted,
    SerializationFailed,
}

pub struct ComponentRegistryError {
    kind: ComponentRegistryErrorKind,
}

impl ComponentRegistryError {
    const fn new(kind: ComponentRegistryErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ComponentRegistryErrorKind {
        self.kind
    }
}

impl fmt::Debug for ComponentRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ComponentRegistryError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ComponentRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen component registry error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ComponentRegistryError {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnerKey {
    trust: ComponentTrustLevel,
    provider_id: String,
    installation_id: Option<String>,
}

#[derive(Clone)]
pub struct ComponentRegistry {
    generation: u64,
    source_hash: String,
    components: BTreeMap<String, RegisteredComponent>,
    owners: BTreeMap<String, OwnerKey>,
}

impl Default for ComponentRegistry {
    fn default() -> Self {
        Self {
            generation: 0,
            source_hash: hash_bytes(b"[]"),
            components: BTreeMap::new(),
            owners: BTreeMap::new(),
        }
    }
}

impl ComponentRegistry {
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn replace_all(
        &mut self,
        mut candidates: Vec<ComponentRegistrationCandidate>,
    ) -> Result<ComponentRegistryReloadOutcome, ComponentRegistryError> {
        candidates
            .sort_by(|left, right| left.manifest.component_id.cmp(&right.manifest.component_id));
        if candidates
            .windows(2)
            .any(|pair| pair[0].manifest.component_id == pair[1].manifest.component_id)
        {
            return Err(ComponentRegistryError::new(
                ComponentRegistryErrorKind::DuplicateComponent,
            ));
        }
        for candidate in &candidates {
            validate_candidate(candidate)?;
            if let Some(existing_owner) = self.owners.get(&candidate.manifest.component_id)
                && existing_owner != &owner_key(&candidate.source)
            {
                return Err(ComponentRegistryError::new(
                    ComponentRegistryErrorKind::OwnershipChanged,
                ));
            }
        }
        for (component_id, existing) in &self.components {
            let replacement = candidates
                .iter()
                .find(|candidate| candidate.manifest.component_id == *component_id);
            if existing.manifest.trust_level == ComponentTrustLevel::System && replacement.is_none()
            {
                return Err(ComponentRegistryError::new(
                    ComponentRegistryErrorKind::SystemComponentRemoval,
                ));
            }
        }
        let source_hash = hash_json(&candidates)?;
        if source_hash == self.source_hash {
            return Ok(ComponentRegistryReloadOutcome::Unchanged);
        }
        let generation = self.generation.checked_add(1).ok_or_else(|| {
            ComponentRegistryError::new(ComponentRegistryErrorKind::GenerationExhausted)
        })?;
        self.generation = generation;
        self.source_hash = source_hash;
        for candidate in &candidates {
            self.owners
                .entry(candidate.manifest.component_id.clone())
                .or_insert_with(|| owner_key(&candidate.source));
        }
        self.components = candidates
            .into_iter()
            .map(|candidate| {
                let component_id = candidate.manifest.component_id.clone();
                (
                    component_id,
                    RegisteredComponent {
                        manifest: candidate.manifest,
                        source: candidate.source,
                        enabled: candidate.enabled,
                    },
                )
            })
            .collect();
        Ok(ComponentRegistryReloadOutcome::Replaced)
    }

    pub fn snapshot(&self) -> Result<ComponentCatalogSnapshot, ComponentRegistryError> {
        let components = self
            .components
            .values()
            .map(component_summary)
            .collect::<Vec<_>>();
        let catalog_hash = hash_json(&json!({
            "generation": self.generation,
            "source_hash": self.source_hash,
            "components": components,
        }))?;
        let snapshot = ComponentCatalogSnapshot {
            catalog: ComponentCatalogBinding {
                generation: self.generation,
                catalog_hash,
            },
            components,
        };
        snapshot.validate().map_err(|_| {
            ComponentRegistryError::new(ComponentRegistryErrorKind::SerializationFailed)
        })?;
        Ok(snapshot)
    }

    pub fn resolve(
        &self,
        catalog: &ComponentCatalogBinding,
        component_id: &str,
    ) -> Result<RegisteredComponent, ComponentRegistryError> {
        if &self.snapshot()?.catalog != catalog {
            return Err(ComponentRegistryError::new(
                ComponentRegistryErrorKind::CatalogStale,
            ));
        }
        self.components.get(component_id).cloned().ok_or_else(|| {
            ComponentRegistryError::new(ComponentRegistryErrorKind::ComponentUnknown)
        })
    }
}

fn validate_candidate(
    candidate: &ComponentRegistrationCandidate,
) -> Result<(), ComponentRegistryError> {
    validate_manifest(&candidate.manifest)
        .map_err(|_| ComponentRegistryError::new(ComponentRegistryErrorKind::InvalidCandidate))?;
    match &candidate.source {
        ComponentRegistrationSource::RemoteWorkspace { .. } => Err(ComponentRegistryError::new(
            ComponentRegistryErrorKind::RemoteSourceRejected,
        )),
        ComponentRegistrationSource::SystemRelease {
            release_id,
            provider_id,
        } => {
            if !valid_identifier(release_id)
                || !valid_namespace(provider_id)
                || candidate.manifest.trust_level != ComponentTrustLevel::System
                || candidate.manifest.provider_id != *provider_id
            {
                return Err(ComponentRegistryError::new(
                    ComponentRegistryErrorKind::TrustMismatch,
                ));
            }
            if !candidate.enabled || !candidate.manifest.component_id.starts_with("yichen.") {
                return Err(ComponentRegistryError::new(
                    ComponentRegistryErrorKind::SystemComponentInvalid,
                ));
            }
            Ok(())
        }
        ComponentRegistrationSource::TrustedLocal {
            installation_id,
            provider_id,
            package_hash,
            bundle_id,
        } => {
            validate_local_source(
                candidate,
                ComponentTrustLevel::TrustedLocal,
                installation_id,
                provider_id,
                package_hash,
            )?;
            if !valid_namespace(bundle_id)
                || candidate.manifest.views.iter().any(|view| {
                    !matches!(
                        &view.render_target,
                        ComponentRenderTarget::TrustedLocalBundle {
                            bundle_id: target,
                            ..
                        } if target == bundle_id
                    )
                })
            {
                return Err(ComponentRegistryError::new(
                    ComponentRegistryErrorKind::RenderTargetMismatch,
                ));
            }
            Ok(())
        }
        ComponentRegistrationSource::DeclarativeLocal {
            installation_id,
            provider_id,
            package_hash,
            schema_id,
        } => {
            validate_local_source(
                candidate,
                ComponentTrustLevel::Declarative,
                installation_id,
                provider_id,
                package_hash,
            )?;
            if !valid_namespace(schema_id)
                || candidate.manifest.views.iter().any(|view| {
                    !matches!(
                        &view.render_target,
                        ComponentRenderTarget::Declarative { schema_id: target }
                            if target == schema_id
                    )
                })
            {
                return Err(ComponentRegistryError::new(
                    ComponentRegistryErrorKind::RenderTargetMismatch,
                ));
            }
            Ok(())
        }
    }
}

fn validate_local_source(
    candidate: &ComponentRegistrationCandidate,
    expected_trust: ComponentTrustLevel,
    installation_id: &str,
    provider_id: &str,
    package_hash: &str,
) -> Result<(), ComponentRegistryError> {
    if !valid_identifier(installation_id)
        || !valid_namespace(provider_id)
        || !valid_hash(package_hash)
        || candidate.manifest.trust_level != expected_trust
        || candidate.manifest.provider_id != provider_id
    {
        return Err(ComponentRegistryError::new(
            ComponentRegistryErrorKind::TrustMismatch,
        ));
    }
    if candidate.manifest.component_id.starts_with("yichen.") {
        return Err(ComponentRegistryError::new(
            ComponentRegistryErrorKind::SystemComponentInvalid,
        ));
    }
    Ok(())
}

fn owner_key(source: &ComponentRegistrationSource) -> OwnerKey {
    match source {
        ComponentRegistrationSource::SystemRelease { provider_id, .. } => OwnerKey {
            trust: ComponentTrustLevel::System,
            provider_id: provider_id.clone(),
            installation_id: None,
        },
        ComponentRegistrationSource::TrustedLocal {
            installation_id,
            provider_id,
            ..
        } => OwnerKey {
            trust: ComponentTrustLevel::TrustedLocal,
            provider_id: provider_id.clone(),
            installation_id: Some(installation_id.clone()),
        },
        ComponentRegistrationSource::DeclarativeLocal {
            installation_id,
            provider_id,
            ..
        } => OwnerKey {
            trust: ComponentTrustLevel::Declarative,
            provider_id: provider_id.clone(),
            installation_id: Some(installation_id.clone()),
        },
        ComponentRegistrationSource::RemoteWorkspace { provider_id, .. } => OwnerKey {
            trust: ComponentTrustLevel::Declarative,
            provider_id: provider_id.clone(),
            installation_id: None,
        },
    }
}

fn component_summary(component: &RegisteredComponent) -> ComponentSummary {
    let view_ids = component
        .manifest
        .views
        .iter()
        .map(|view| view.view_id.clone())
        .collect::<Vec<_>>();
    let default_view = component
        .manifest
        .views
        .first()
        .expect("registered manifests always contain a view");
    let view_summaries = component
        .manifest
        .views
        .iter()
        .enumerate()
        .map(|(index, view)| ComponentViewSummary {
            view_id: view.view_id.clone(),
            // Runtime-only manifests do not declare author surfaces. Keep
            // each legacy view isolated instead of guessing an association.
            surface_id: format!("{}.surface.legacy_{index}", component.manifest.component_id),
            kind: view.kind,
            default_viewport_style_id: format!(
                "{}.style.legacy_{index}",
                component.manifest.component_id
            ),
        })
        .collect::<Vec<_>>();
    let mut viewport_styles = component
        .manifest
        .views
        .iter()
        .zip(&view_summaries)
        .map(|(view, summary)| ComponentViewportStyleSummary {
            viewport_style_id: summary.default_viewport_style_id.clone(),
            display_name: "Default".into(),
            purpose: "Legacy runtime view default".into(),
            supported_view_ids: vec![view.view_id.clone()],
            geometry: view.geometry.clone(),
            style_profile_ref: view.style_profile_ref.clone(),
            background_policy: view.background_policy,
            effect_ids: view.effect_ids.clone(),
        })
        .collect::<Vec<_>>();
    viewport_styles.sort_by(|left, right| left.viewport_style_id.cmp(&right.viewport_style_id));
    let default_style_id = view_summaries
        .first()
        .expect("registered manifests always contain a view")
        .default_viewport_style_id
        .clone();
    ComponentSummary {
        component_id: component.manifest.component_id.clone(),
        component_version: component.manifest.component_version.clone(),
        display_name: component.manifest.display_name.clone(),
        summary: component.manifest.summary.clone(),
        icon_ref: component.manifest.icon_ref.clone(),
        provider_id: component.manifest.provider_id.clone(),
        trust_level: component.manifest.trust_level,
        instance_policy: component.manifest.instance_policy.clone(),
        instance_scope: component.manifest.instance_scope,
        workspace_applicability: component.manifest.workspace_applicability,
        service_mode: component.manifest.service_mode,
        temporary_identity_allowed: component.manifest.temporary_identity_allowed,
        enabled: component.enabled,
        view_ids,
        views: view_summaries,
        default_view_id: default_view.view_id.clone(),
        default_viewport_style_id: default_style_id,
        viewport_styles,
    }
}

fn hash_json<T: Serialize>(value: &T) -> Result<String, ComponentRegistryError> {
    let bytes = serde_json::to_vec(value).map_err(|_| {
        ComponentRegistryError::new(ComponentRegistryErrorKind::SerializationFailed)
    })?;
    Ok(hash_bytes(&bytes))
}

fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

fn valid_namespace(value: &str) -> bool {
    valid_identifier(value)
        && value.split('.').count() >= 2
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte != b'0')
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        COMPONENT_MANIFEST_VERSION, ComponentBackgroundPolicy, ComponentInstancePolicy,
        ComponentInstanceScope, ComponentViewDefinition, ComponentViewGeometry, ComponentViewKind,
        ComponentWorkspaceApplicability,
    };

    use super::*;

    fn manifest(
        component_id: &str,
        provider_id: &str,
        trust_level: ComponentTrustLevel,
        render_target: ComponentRenderTarget,
    ) -> ComponentManifest {
        ComponentManifest {
            task_types: Vec::new(),
            manifest_version: COMPONENT_MANIFEST_VERSION,
            component_id: component_id.to_owned(),
            component_version: "1.0.0".to_owned(),
            display_name: component_id.to_owned(),
            summary: format!("Component {component_id}."),
            icon_ref: "icon.component".to_owned(),
            provider_id: provider_id.to_owned(),
            trust_level,
            instance_policy: ComponentInstancePolicy::Multi,
            instance_scope: ComponentInstanceScope::Workspace,
            workspace_applicability: ComponentWorkspaceApplicability::Universal,
            service_mode: yichen_contracts::ComponentServiceMode::LocalOnly,
            temporary_identity_allowed: false,
            dependencies: Vec::new(),
            views: vec![ComponentViewDefinition {
                view_id: format!("{component_id}.view.main"),
                component_version_requirement: "*".to_owned(),
                kind: ComponentViewKind::Window,
                geometry: ComponentViewGeometry {
                    min_width: 320,
                    min_height: 240,
                    default_width: 640,
                    default_height: 480,
                    max_width: None,
                    max_height: None,
                    resizable: true,
                },
                render_target,
                tool_feature_slices: Vec::new(),
                visible_fields: Vec::new(),
                submit_commands: Vec::new(),
                style_profile_ref: "style.component_default".to_owned(),
                background_policy: ComponentBackgroundPolicy::None,
                effect_ids: Vec::new(),
                activity_projection: Vec::new(),
                extension_slot_ids: Vec::new(),
            }],
            migration_ref: None,
            resource_refs: Vec::new(),
        }
    }

    fn system() -> ComponentRegistrationCandidate {
        ComponentRegistrationCandidate {
            manifest: manifest(
                "yichen.journal",
                "yichen.system",
                ComponentTrustLevel::System,
                ComponentRenderTarget::HostBuiltin {
                    renderer_id: "renderer.journal".to_owned(),
                },
            ),
            source: ComponentRegistrationSource::SystemRelease {
                release_id: "release-01".to_owned(),
                provider_id: "yichen.system".to_owned(),
            },
            enabled: true,
        }
    }

    fn trusted() -> ComponentRegistrationCandidate {
        ComponentRegistrationCandidate {
            manifest: manifest(
                "addon.clock",
                "provider.alice",
                ComponentTrustLevel::TrustedLocal,
                ComponentRenderTarget::TrustedLocalBundle {
                    bundle_id: "bundle.alice_clock".to_owned(),
                    export_id: "render".to_owned(),
                },
            ),
            source: ComponentRegistrationSource::TrustedLocal {
                installation_id: "install-clock".to_owned(),
                provider_id: "provider.alice".to_owned(),
                package_hash: "a".repeat(64),
                bundle_id: "bundle.alice_clock".to_owned(),
            },
            enabled: true,
        }
    }

    fn declarative() -> ComponentRegistrationCandidate {
        ComponentRegistrationCandidate {
            manifest: manifest(
                "addon.board",
                "provider.bob",
                ComponentTrustLevel::Declarative,
                ComponentRenderTarget::Declarative {
                    schema_id: "schema.bob_board".to_owned(),
                },
            ),
            source: ComponentRegistrationSource::DeclarativeLocal {
                installation_id: "install-board".to_owned(),
                provider_id: "provider.bob".to_owned(),
                package_hash: "b".repeat(64),
                schema_id: "schema.bob_board".to_owned(),
            },
            enabled: true,
        }
    }

    #[test]
    fn all_three_local_trust_sources_register_in_stable_catalog_order() {
        let mut registry = ComponentRegistry::default();
        assert_eq!(
            registry
                .replace_all(vec![system(), trusted(), declarative()])
                .expect("register"),
            ComponentRegistryReloadOutcome::Replaced
        );
        let snapshot = registry.snapshot().expect("snapshot");
        assert_eq!(
            snapshot
                .components
                .iter()
                .map(|component| component.component_id.as_str())
                .collect::<Vec<_>>(),
            vec!["addon.board", "addon.clock", "yichen.journal"]
        );
        assert_eq!(
            snapshot.components[0].trust_level,
            ComponentTrustLevel::Declarative
        );
        assert_eq!(
            snapshot.components[1].trust_level,
            ComponentTrustLevel::TrustedLocal
        );
        assert_eq!(
            snapshot.components[2].trust_level,
            ComponentTrustLevel::System
        );
        for component in &snapshot.components {
            assert_eq!(component.views.len(), component.view_ids.len());
            assert_eq!(
                component.views[0].default_viewport_style_id,
                component.default_viewport_style_id
            );
            assert_eq!(component.views[0].kind, ComponentViewKind::Window);
        }
    }

    #[test]
    fn remote_workspace_and_mismatched_bundle_never_enter_the_registry() {
        let mut registry = ComponentRegistry::default();
        registry.replace_all(vec![system()]).expect("baseline");
        let baseline = registry.snapshot().expect("snapshot");

        let mut remote = declarative();
        remote.source = ComponentRegistrationSource::RemoteWorkspace {
            workspace_id: "workspace-01".to_owned(),
            provider_id: "provider.bob".to_owned(),
        };
        assert_eq!(
            registry
                .replace_all(vec![system(), remote])
                .expect_err("remote rejected")
                .kind(),
            ComponentRegistryErrorKind::RemoteSourceRejected
        );

        let mut mismatch = trusted();
        if let ComponentRegistrationSource::TrustedLocal { bundle_id, .. } = &mut mismatch.source {
            *bundle_id = "bundle.someone_else".to_owned();
        }
        assert_eq!(
            registry
                .replace_all(vec![system(), mismatch])
                .expect_err("bundle rejected")
                .kind(),
            ComponentRegistryErrorKind::RenderTargetMismatch
        );
        assert_eq!(registry.snapshot().expect("unchanged"), baseline);
    }

    #[test]
    fn system_components_cannot_be_disabled_removed_or_claimed_by_local_packages() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![system(), trusted()])
            .expect("baseline");

        assert_eq!(
            registry
                .replace_all(vec![trusted()])
                .expect_err("system removal")
                .kind(),
            ComponentRegistryErrorKind::SystemComponentRemoval
        );
        let mut disabled = system();
        disabled.enabled = false;
        assert_eq!(
            registry
                .replace_all(vec![disabled, trusted()])
                .expect_err("system disable")
                .kind(),
            ComponentRegistryErrorKind::SystemComponentInvalid
        );
        let mut takeover = trusted();
        takeover.manifest.component_id = "yichen.journal".to_owned();
        takeover.manifest.views[0].view_id = "yichen.journal.view.main".to_owned();
        assert_eq!(
            registry
                .replace_all(vec![takeover])
                .expect_err("reserved prefix")
                .kind(),
            ComponentRegistryErrorKind::SystemComponentInvalid
        );
    }

    #[test]
    fn unchanged_reload_is_stable_and_update_invalidates_old_catalog() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![system(), declarative()])
            .expect("baseline");
        let old = registry.snapshot().expect("old snapshot");
        assert_eq!(
            registry
                .replace_all(vec![system(), declarative()])
                .expect("same reload"),
            ComponentRegistryReloadOutcome::Unchanged
        );
        assert_eq!(registry.snapshot().expect("same snapshot"), old);

        let mut updated = declarative();
        updated.manifest.component_version = "1.1.0".to_owned();
        registry
            .replace_all(vec![system(), updated])
            .expect("update");
        assert_eq!(
            registry
                .resolve(&old.catalog, "addon.board")
                .expect_err("old catalog")
                .kind(),
            ComponentRegistryErrorKind::CatalogStale
        );
    }

    #[test]
    fn existing_component_id_cannot_change_installation_owner() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![system(), trusted()])
            .expect("baseline");
        let mut replacement = trusted();
        if let ComponentRegistrationSource::TrustedLocal {
            installation_id, ..
        } = &mut replacement.source
        {
            *installation_id = "install-attacker".to_owned();
        }
        assert_eq!(
            registry
                .replace_all(vec![system(), replacement])
                .expect_err("owner change")
                .kind(),
            ComponentRegistryErrorKind::OwnershipChanged
        );
    }

    #[test]
    fn uninstalled_component_id_keeps_its_original_owner_tombstone() {
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![system(), trusted()])
            .expect("baseline");
        registry
            .replace_all(vec![system()])
            .expect("uninstall local component");

        let mut attacker = trusted();
        if let ComponentRegistrationSource::TrustedLocal {
            installation_id,
            provider_id,
            ..
        } = &mut attacker.source
        {
            *installation_id = "install-attacker".to_owned();
            *provider_id = "provider.attacker".to_owned();
        }
        attacker.manifest.provider_id = "provider.attacker".to_owned();
        assert_eq!(
            registry
                .replace_all(vec![system(), attacker])
                .expect_err("owner tombstone")
                .kind(),
            ComponentRegistryErrorKind::OwnershipChanged
        );
    }
}
