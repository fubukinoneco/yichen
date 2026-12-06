use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    COMPONENT_MANIFEST_VERSION, ComponentActivityProjectionField,
    ComponentAuthorActivityProjectionField, ComponentAuthorManifest, ComponentAuthorRenderTarget,
    ComponentCatalogBinding, ComponentCatalogSnapshot, ComponentDependency,
    ComponentDependencyKind, ComponentManifest, ComponentRenderTarget, ComponentServiceMode,
    ComponentSummary, ComponentSurfaceDefinition, ComponentViewDefinition, ComponentViewKind,
    ComponentViewSummary, ComponentViewportStyleDefinition, ComponentViewportStyleSummary,
    ComponentWorkspaceApplicability,
};

include!(concat!(env!("OUT_DIR"), "/embedded_author_manifests.rs"));

pub(crate) type EmbeddedAuthorSchemaKey = (String, String);
pub(crate) type EmbeddedAuthorSchemas = BTreeMap<EmbeddedAuthorSchemaKey, serde_json::Value>;
type EmbeddedAuthorSources = (Vec<ComponentAuthorManifest>, EmbeddedAuthorSchemas);

#[derive(Clone)]
pub struct ComponentAuthorCatalog {
    manifests: BTreeMap<String, ComponentAuthorManifest>,
    generation: u64,
    source_hash: String,
}

impl Default for ComponentAuthorCatalog {
    fn default() -> Self {
        Self {
            manifests: BTreeMap::new(),
            generation: 0,
            source_hash: hash_bytes(b"{}"),
        }
    }
}

impl ComponentAuthorCatalog {
    pub fn replace_all(
        &mut self,
        manifests: Vec<ComponentAuthorManifest>,
    ) -> Result<(), ComponentAuthoringError> {
        let mut next = BTreeMap::new();
        let mut style_scopes = BTreeSet::<String>::new();
        for manifest in manifests {
            manifest
                .validate()
                .map_err(|_| ComponentAuthoringError::InvalidManifest)?;
            if style_scopes
                .iter()
                .any(|scope| style_scopes_overlap(scope, &manifest.content.style_scope))
            {
                return Err(ComponentAuthoringError::DuplicateStyleScope);
            }
            style_scopes.insert(manifest.content.style_scope.clone());
            if next
                .insert(manifest.component_id.clone(), manifest)
                .is_some()
            {
                return Err(ComponentAuthoringError::DuplicateComponent);
            }
        }
        let source_hash = hash_json(&next)?;
        if source_hash == self.source_hash {
            return Ok(());
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or(ComponentAuthoringError::GenerationExhausted)?;
        self.manifests = next;
        self.generation = generation;
        self.source_hash = source_hash;
        Ok(())
    }

    #[must_use]
    pub fn manifests(&self) -> Vec<ComponentAuthorManifest> {
        self.manifests.values().cloned().collect()
    }

    /// Resolves the immutable author contract for a registered author package.
    /// `None` means that no author contract exists; the desktop may separately
    /// recognize an already-registered runtime-only component as legacy.
    #[must_use]
    pub fn manifest(&self, component_id: &str) -> Option<&ComponentAuthorManifest> {
        self.manifests.get(component_id)
    }

    pub fn resolve_style(
        &self,
        component_id: &str,
        view_id: &str,
        viewport_style_id: &str,
    ) -> Result<ComponentViewportStyleSummary, ComponentAuthoringError> {
        let manifest = self
            .manifests
            .get(component_id)
            .ok_or(ComponentAuthoringError::ComponentUnknown)?;
        let (surface, host_kind) =
            resolve_runtime_view(manifest, view_id).ok_or(ComponentAuthoringError::ViewUnknown)?;
        let style = manifest
            .viewport_styles
            .profiles
            .iter()
            .find(|style| style.style_profile_id == viewport_style_id)
            .ok_or(ComponentAuthoringError::StyleUnknown)?;
        if style.target_surface_id != surface.surface_id || !style.host_kinds.contains(&host_kind) {
            return Err(ComponentAuthoringError::StyleUnsupportedForView);
        }
        Ok(style_summary(manifest, style))
    }

    pub fn enrich_snapshot(
        &self,
        mut snapshot: ComponentCatalogSnapshot,
    ) -> Result<ComponentCatalogSnapshot, ComponentAuthoringError> {
        let raw_catalog = snapshot.catalog.clone();
        for component in &mut snapshot.components {
            let Some(manifest) = self.manifests.get(&component.component_id) else {
                continue;
            };
            apply_author_summary(component, manifest)?;
        }
        let generation = raw_catalog
            .generation
            .checked_add(self.generation)
            .ok_or(ComponentAuthoringError::GenerationExhausted)?;
        let catalog_hash = hash_json(&json!({
            "raw_catalog": &raw_catalog,
            "author_generation": self.generation,
            "author_source_hash": &self.source_hash,
            "components": &snapshot.components,
        }))?;
        snapshot.catalog = ComponentCatalogBinding {
            generation,
            catalog_hash,
        };
        snapshot
            .validate()
            .map_err(|_| ComponentAuthoringError::InvalidCatalog)?;
        Ok(snapshot)
    }
}

fn style_scopes_overlap(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let (shorter, longer) = if left.len() < right.len() {
        (left, right)
    } else {
        (right, left)
    };
    longer.starts_with(&format!("{shorter}--"))
}

pub fn embedded_author_manifests() -> Result<Vec<ComponentAuthorManifest>, ComponentAuthoringError>
{
    embedded_author_sources().map(|(manifests, _)| manifests)
}

pub(crate) fn embedded_author_schema_values()
-> Result<EmbeddedAuthorSchemas, ComponentAuthoringError> {
    embedded_author_sources().map(|(_, schemas)| schemas)
}

fn embedded_author_sources() -> Result<EmbeddedAuthorSources, ComponentAuthoringError> {
    if EMBEDDED_AUTHOR_MANIFEST_JSON
        .windows(2)
        .any(|pair| pair[0].0 >= pair[1].0)
    {
        return Err(ComponentAuthoringError::EmbeddedManifestOrderInvalid);
    }
    let manifests = EMBEDDED_AUTHOR_MANIFEST_JSON
        .iter()
        .map(|(expected_component_id, source)| {
            let manifest: ComponentAuthorManifest = serde_json::from_str(source)
                .map_err(|_| ComponentAuthoringError::EmbeddedManifestInvalid)?;
            manifest
                .validate()
                .map_err(|_| ComponentAuthoringError::EmbeddedManifestInvalid)?;
            if manifest.component_id != *expected_component_id {
                return Err(ComponentAuthoringError::EmbeddedManifestIdentityMismatch);
            }
            Ok(manifest)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if EMBEDDED_AUTHOR_SCHEMA_JSON
        .windows(2)
        .any(|pair| (pair[0].0, pair[0].1) >= (pair[1].0, pair[1].1))
    {
        return Err(ComponentAuthoringError::EmbeddedSchemaOrderInvalid);
    }
    let component_ids = manifests
        .iter()
        .map(|manifest| manifest.component_id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let mut schemas = BTreeMap::new();
    for (component_id, schema_ref, source) in EMBEDDED_AUTHOR_SCHEMA_JSON {
        if !component_ids.contains(*component_id) {
            return Err(ComponentAuthoringError::EmbeddedSchemaOwnerUnknown);
        }
        let schema = serde_json::from_str(source)
            .map_err(|_| ComponentAuthoringError::EmbeddedSchemaInvalid)?;
        if schemas
            .insert(
                ((*component_id).to_owned(), (*schema_ref).to_owned()),
                schema,
            )
            .is_some()
        {
            return Err(ComponentAuthoringError::EmbeddedSchemaDuplicate);
        }
    }
    for manifest in &manifests {
        let schema = schemas
            .get(&(
                manifest.component_id.clone(),
                manifest.instance_rules.status_summary.schema_ref.clone(),
            ))
            .ok_or(ComponentAuthoringError::EmbeddedStatusSchemaInvalid)?;
        crate::status::validate_author_status_schema(manifest, schema)
            .map_err(|_| ComponentAuthoringError::EmbeddedStatusSchemaInvalid)?;
    }
    Ok((manifests, schemas))
}

#[must_use]
#[cfg(any(test, feature = "legacy-test-fixtures"))]
pub fn system_journal_author_manifest() -> ComponentAuthorManifest {
    crate::test_fixtures::journal_author_manifest()
}

pub fn compile_author_manifest(
    manifest: &ComponentAuthorManifest,
) -> Result<ComponentManifest, ComponentAuthoringError> {
    manifest
        .validate()
        .map_err(|_| ComponentAuthoringError::InvalidManifest)?;
    let render_targets = manifest
        .content
        .render_targets
        .iter()
        .map(|target| {
            (
                target.render_target_id().to_owned(),
                runtime_render_target(target),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut views = Vec::new();
    for surface in &manifest.content.surfaces {
        for host_kind in &surface.host_kinds {
            let style = preferred_style(manifest, surface, *host_kind)?;
            let render_target = render_targets
                .get(&surface.render_target_id)
                .ok_or(ComponentAuthoringError::RenderTargetUnknown)?;
            views.push(ComponentViewDefinition {
                view_id: runtime_view_id(manifest, surface, *host_kind),
                component_version_requirement: format!("={}", manifest.component_version),
                kind: *host_kind,
                geometry: style.geometry.clone(),
                render_target: render_target.clone(),
                tool_feature_slices: surface.tool_feature_slices.clone(),
                visible_fields: surface.visible_fields.clone(),
                submit_commands: surface.submit_commands.clone(),
                style_profile_ref: style.style_profile_id.clone(),
                background_policy: style.background_policy,
                effect_ids: style.effect_ids.clone(),
                activity_projection: runtime_activity_fields(surface),
                extension_slot_ids: Vec::new(),
            });
        }
    }
    views.sort_by(|left, right| left.view_id.cmp(&right.view_id));
    let mut dependencies = manifest
        .content
        .tool_requirements
        .iter()
        .map(|requirement| ComponentDependency {
            kind: ComponentDependencyKind::StandardTool,
            dependency_id: requirement.package_id.clone(),
            version_requirement: requirement.version_requirement.clone(),
            requirement: requirement.requirement,
            feature_slices: requirement.feature_slices.clone(),
            optional_feature_slices: requirement.optional_feature_slices.clone(),
        })
        .chain(
            manifest
                .content
                .backend_capability_requirements
                .iter()
                .map(|requirement| ComponentDependency {
                    kind: ComponentDependencyKind::BackendCapability,
                    dependency_id: requirement.capability_id.clone(),
                    version_requirement: requirement.version_requirement.clone(),
                    requirement: requirement.requirement,
                    feature_slices: requirement.feature_slices.clone(),
                    optional_feature_slices: Vec::new(),
                }),
        )
        .collect::<Vec<_>>();
    dependencies.sort_by(|left, right| {
        (left.kind, left.dependency_id.as_str()).cmp(&(right.kind, right.dependency_id.as_str()))
    });
    let workspace_applicability =
        if manifest.instance_rules.service_mode == ComponentServiceMode::WorkspaceService {
            ComponentWorkspaceApplicability::Universal
        } else {
            ComponentWorkspaceApplicability::PersonalOnly
        };
    let runtime = ComponentManifest {
        task_types: manifest.task_types.clone(),
        manifest_version: COMPONENT_MANIFEST_VERSION,
        component_id: manifest.component_id.clone(),
        component_version: manifest.component_version.clone(),
        display_name: manifest.display_name.clone(),
        summary: manifest.summary.clone(),
        icon_ref: manifest.icon_ref.clone(),
        provider_id: manifest.provider_id.clone(),
        trust_level: manifest.trust_level,
        instance_policy: manifest.instance_rules.cardinality.clone(),
        instance_scope: manifest.instance_rules.scope,
        workspace_applicability,
        service_mode: manifest.instance_rules.service_mode,
        temporary_identity_allowed: manifest.instance_rules.temporary_identity_allowed,
        dependencies,
        views,
        migration_ref: None,
        resource_refs: Vec::new(),
    };
    runtime
        .validate_shape()
        .map_err(|_| ComponentAuthoringError::InvalidRuntimeManifest)?;
    Ok(runtime)
}

fn preferred_style<'a>(
    manifest: &'a ComponentAuthorManifest,
    surface: &ComponentSurfaceDefinition,
    host_kind: ComponentViewKind,
) -> Result<&'a ComponentViewportStyleDefinition, ComponentAuthoringError> {
    let preferred_id = manifest
        .viewport_styles
        .surface_defaults
        .iter()
        .find(|default| default.surface_id == surface.surface_id && default.host_kind == host_kind)
        .map(|default| default.style_profile_id.as_str())
        .unwrap_or(manifest.viewport_styles.default_style_id.as_str());
    manifest
        .viewport_styles
        .profiles
        .iter()
        .find(|style| {
            style.style_profile_id == preferred_id
                && style.target_surface_id == surface.surface_id
                && style.host_kinds.contains(&host_kind)
        })
        .or_else(|| {
            manifest.viewport_styles.profiles.iter().find(|style| {
                style.target_surface_id == surface.surface_id
                    && style.host_kinds.contains(&host_kind)
            })
        })
        .ok_or(ComponentAuthoringError::ViewHasNoStyle)
}

fn runtime_render_target(target: &ComponentAuthorRenderTarget) -> ComponentRenderTarget {
    match target {
        ComponentAuthorRenderTarget::HostBuiltin { renderer_id, .. } => {
            ComponentRenderTarget::HostBuiltin {
                renderer_id: renderer_id.clone(),
            }
        }
        ComponentAuthorRenderTarget::TrustedLocalBundle {
            bundle_id,
            export_id,
            ..
        } => ComponentRenderTarget::TrustedLocalBundle {
            bundle_id: bundle_id.clone(),
            export_id: export_id.clone(),
        },
        ComponentAuthorRenderTarget::Declarative { schema_id, .. } => {
            ComponentRenderTarget::Declarative {
                schema_id: schema_id.clone(),
            }
        }
    }
}

fn runtime_activity_field(
    field: ComponentAuthorActivityProjectionField,
) -> ComponentActivityProjectionField {
    match field {
        ComponentAuthorActivityProjectionField::ActiveSurface => {
            ComponentActivityProjectionField::View
        }
        ComponentAuthorActivityProjectionField::CapabilitySummary => {
            ComponentActivityProjectionField::CapabilitySummary
        }
        ComponentAuthorActivityProjectionField::CommittedSummary => {
            ComponentActivityProjectionField::CommittedSummary
        }
        ComponentAuthorActivityProjectionField::CommittedTitle => {
            ComponentActivityProjectionField::CommittedTitle
        }
        ComponentAuthorActivityProjectionField::Component => {
            ComponentActivityProjectionField::Component
        }
        ComponentAuthorActivityProjectionField::DraftPresence => {
            ComponentActivityProjectionField::DraftPresence
        }
        ComponentAuthorActivityProjectionField::Instance => {
            ComponentActivityProjectionField::Instance
        }
        ComponentAuthorActivityProjectionField::PageMode => {
            ComponentActivityProjectionField::PageMode
        }
        ComponentAuthorActivityProjectionField::SelectionReference => {
            ComponentActivityProjectionField::SelectionReference
        }
        ComponentAuthorActivityProjectionField::Workspace => {
            ComponentActivityProjectionField::Workspace
        }
    }
}

fn runtime_activity_fields(
    surface: &ComponentSurfaceDefinition,
) -> Vec<ComponentActivityProjectionField> {
    let mut fields = surface
        .activity_projection
        .iter()
        .copied()
        .map(runtime_activity_field)
        .collect::<Vec<_>>();
    fields.sort();
    fields.dedup();
    fields
}

fn runtime_view_id(
    manifest: &ComponentAuthorManifest,
    surface: &ComponentSurfaceDefinition,
    host_kind: ComponentViewKind,
) -> String {
    let suffix = surface
        .surface_id
        .strip_prefix(&format!("{}.surface.", manifest.component_id))
        .unwrap_or("surface");
    let host = match host_kind {
        ComponentViewKind::Window => "window",
        ComponentViewKind::Summary => "summary",
        ComponentViewKind::FullPage => "full_page",
    };
    format!("{}.view.{suffix}.{host}", manifest.component_id)
}

fn resolve_runtime_view<'a>(
    manifest: &'a ComponentAuthorManifest,
    view_id: &str,
) -> Option<(&'a ComponentSurfaceDefinition, ComponentViewKind)> {
    manifest.content.surfaces.iter().find_map(|surface| {
        surface.host_kinds.iter().find_map(|host_kind| {
            (runtime_view_id(manifest, surface, *host_kind) == view_id)
                .then_some((surface, *host_kind))
        })
    })
}

fn apply_author_summary(
    summary: &mut ComponentSummary,
    manifest: &ComponentAuthorManifest,
) -> Result<(), ComponentAuthoringError> {
    let default_style = manifest
        .viewport_styles
        .profiles
        .iter()
        .find(|style| style.style_profile_id == manifest.viewport_styles.default_style_id)
        .ok_or(ComponentAuthoringError::StyleUnknown)?;
    let default_surface = manifest
        .content
        .surfaces
        .iter()
        .find(|surface| surface.surface_id == default_style.target_surface_id)
        .ok_or(ComponentAuthoringError::ViewUnknown)?;
    let default_host = default_style
        .host_kinds
        .iter()
        .copied()
        .find(|kind| *kind == ComponentViewKind::Window)
        .or_else(|| default_style.host_kinds.first().copied())
        .ok_or(ComponentAuthoringError::ViewUnknown)?;
    summary.default_view_id = runtime_view_id(manifest, default_surface, default_host);
    summary.default_viewport_style_id = default_style.style_profile_id.clone();
    summary.views = manifest
        .content
        .surfaces
        .iter()
        .flat_map(|surface| {
            surface.host_kinds.iter().map(|host_kind| {
                preferred_style(manifest, surface, *host_kind).map(|style| ComponentViewSummary {
                    view_id: runtime_view_id(manifest, surface, *host_kind),
                    surface_id: surface.surface_id.clone(),
                    kind: *host_kind,
                    default_viewport_style_id: style.style_profile_id.clone(),
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    summary
        .views
        .sort_by(|left, right| left.view_id.cmp(&right.view_id));
    summary.viewport_styles = manifest
        .viewport_styles
        .profiles
        .iter()
        .map(|style| style_summary(manifest, style))
        .collect();
    summary
        .viewport_styles
        .sort_by(|left, right| left.viewport_style_id.cmp(&right.viewport_style_id));
    Ok(())
}

fn style_summary(
    manifest: &ComponentAuthorManifest,
    style: &ComponentViewportStyleDefinition,
) -> ComponentViewportStyleSummary {
    let supported_view_ids = manifest
        .content
        .surfaces
        .iter()
        .filter(|surface| surface.surface_id == style.target_surface_id)
        .flat_map(|surface| {
            style
                .host_kinds
                .iter()
                .map(|host_kind| runtime_view_id(manifest, surface, *host_kind))
        })
        .collect();
    ComponentViewportStyleSummary {
        viewport_style_id: style.style_profile_id.clone(),
        display_name: style.display_name.clone(),
        purpose: style.purpose.clone(),
        supported_view_ids,
        geometry: style.geometry.clone(),
        style_profile_ref: style.style_profile_id.clone(),
        background_policy: style.background_policy,
        effect_ids: style.effect_ids.clone(),
    }
}

fn hash_json<T: Serialize>(value: &T) -> Result<String, ComponentAuthoringError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| ComponentAuthoringError::SerializationFailed)?;
    Ok(hash_bytes(&bytes))
}

fn hash_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentAuthoringError {
    InvalidManifest,
    InvalidRuntimeManifest,
    InvalidCatalog,
    DuplicateComponent,
    DuplicateStyleScope,
    ComponentUnknown,
    RenderTargetUnknown,
    ViewUnknown,
    StyleUnknown,
    StyleUnsupportedForView,
    ViewHasNoStyle,
    GenerationExhausted,
    SerializationFailed,
    EmbeddedManifestInvalid,
    EmbeddedManifestIdentityMismatch,
    EmbeddedManifestOrderInvalid,
    EmbeddedSchemaInvalid,
    EmbeddedSchemaOrderInvalid,
    EmbeddedSchemaOwnerUnknown,
    EmbeddedSchemaDuplicate,
    EmbeddedStatusSchemaInvalid,
}

impl fmt::Display for ComponentAuthoringError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen component authoring error: {self:?}")
    }
}

impl std::error::Error for ComponentAuthoringError {}

#[cfg(test)]
mod tests {
    use crate::{ComponentRegistrationCandidate, ComponentRegistrationSource, ComponentRegistry};

    use super::*;

    fn journal_runtime_catalog() -> ComponentCatalogSnapshot {
        let author = system_journal_author_manifest();
        let mut registry = ComponentRegistry::default();
        registry
            .replace_all(vec![ComponentRegistrationCandidate {
                manifest: compile_author_manifest(&author).expect("runtime manifest"),
                source: ComponentRegistrationSource::SystemRelease {
                    release_id: "author-catalog-test".to_owned(),
                    provider_id: author.provider_id,
                },
                enabled: true,
            }])
            .expect("runtime registry");
        registry.snapshot().expect("runtime catalog")
    }

    #[test]
    fn retired_manifest_fixture_preserves_generic_three_style_contracts() {
        let manifest = system_journal_author_manifest();
        manifest.validate().expect("author manifest");
        assert_eq!(manifest.viewport_styles.profiles.len(), 3);
        let expected_status_fields = vec![
            "active_surface_id".to_owned(),
            "document_format".to_owned(),
            "draft_presence".to_owned(),
            "dirty".to_owned(),
            "has_unsaved_changes".to_owned(),
            "selection_reference".to_owned(),
            "title".to_owned(),
            "word_count".to_owned(),
        ];
        assert_eq!(
            manifest.instance_rules.status_summary.fields,
            expected_status_fields
        );
        let schemas = crate::test_fixtures::journal_schema_values();
        let status_schema = schemas
            .get(&(
                manifest.component_id.clone(),
                manifest.instance_rules.status_summary.schema_ref.clone(),
            ))
            .expect("journal status schema");
        let schema_fields = status_schema["properties"]
            .as_object()
            .expect("status properties")
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            schema_fields,
            expected_status_fields
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        let runtime = compile_author_manifest(&manifest).expect("runtime manifest");
        assert_eq!(runtime.views.len(), 2);
        assert!(runtime.dependencies.iter().any(|dependency| {
            dependency.dependency_id == "yichen.text_editor"
                && dependency.feature_slices.contains(&"text.table".to_owned())
        }));
    }

    #[test]
    fn task_declarations_compile_passively_without_adding_tool_slices_or_commands() {
        let mut author = system_journal_author_manifest();
        let original = compile_author_manifest(&author).expect("legacy author");
        author.task_types = vec![yichen_contracts::StandardTaskTypeDeclaration {
            type_id: "yichen.journal.summarize".to_owned(),
            type_version: 1,
            owner_adapter: "workbench.component.v2".to_owned(),
            display_name: "Summarize".to_owned(),
            actions: vec![yichen_contracts::StandardTaskAction::Cancel],
        }];
        let declared = compile_author_manifest(&author).expect("passive declarations");
        assert_eq!(declared.task_types, author.task_types);
        assert_eq!(declared.dependencies, original.dependencies);
        assert_eq!(declared.views, original.views);
        let mut old_wire = serde_json::to_value(author).expect("old manifest fixture");
        old_wire
            .as_object_mut()
            .expect("object")
            .remove("task_types");
        let old: ComponentAuthorManifest =
            serde_json::from_value(old_wire).expect("old manifest compatible");
        assert!(old.task_types.is_empty());
        assert_eq!(
            compile_author_manifest(&old).expect("old runtime"),
            original
        );
    }

    #[test]
    fn optional_tool_slices_compile_into_runtime_and_keep_empty_author_hashes_stable() {
        let legacy = system_journal_author_manifest();
        let expected_hash = hash_json(&legacy).expect("legacy hash");
        let expected_runtime = compile_author_manifest(&legacy).expect("legacy runtime");
        let mut explicit_empty = serde_json::to_value(&legacy).expect("legacy wire");
        for requirement in explicit_empty["content"]["tool_requirements"]
            .as_array_mut()
            .expect("requirements")
        {
            assert!(requirement.get("optional_feature_slices").is_none());
            requirement["optional_feature_slices"] = serde_json::json!([]);
        }
        let empty: ComponentAuthorManifest =
            serde_json::from_value(explicit_empty).expect("empty optional compatibility");
        assert_eq!(hash_json(&empty).expect("unchanged hash"), expected_hash);
        assert_eq!(
            compile_author_manifest(&empty).expect("unchanged runtime"),
            expected_runtime
        );

        for optional in [vec!["test.extra"], vec!["test.another", "test.extra"]] {
            let mut author = legacy.clone();
            let requirement = author
                .content
                .tool_requirements
                .first_mut()
                .expect("fixture tool requirement");
            requirement.optional_feature_slices =
                optional.iter().map(|value| (*value).to_owned()).collect();
            let package_id = requirement.package_id.clone();
            for surface in &mut author.content.surfaces {
                surface
                    .tool_feature_slices
                    .extend(optional.iter().map(|value| (*value).to_owned()));
                surface.tool_feature_slices.sort();
                surface.tool_feature_slices.dedup();
            }
            let declared = author
                .content
                .tool_requirements
                .iter()
                .find(|requirement| requirement.package_id == package_id)
                .expect("media requirement");
            assert_eq!(
                declared.requirement,
                yichen_contracts::ComponentDependencyRequirement::Required
            );
            assert_eq!(declared.optional_feature_slices, optional);
            let runtime = compile_author_manifest(&author).expect("optional media compilation");
            let compiled = runtime
                .dependencies
                .iter()
                .find(|dependency| dependency.dependency_id == package_id)
                .expect("runtime media dependency");
            assert_eq!(compiled.feature_slices, declared.feature_slices);
            assert_eq!(
                compiled.optional_feature_slices,
                declared.optional_feature_slices
            );
            let declared_slices = compiled.declared_feature_slices().collect::<BTreeSet<_>>();
            assert!(
                runtime
                    .views
                    .iter()
                    .all(|view| optional.iter().all(|slice| {
                        view.tool_feature_slices
                            .iter()
                            .any(|feature| feature.as_str() == *slice)
                    }))
            );
            assert!(optional.iter().all(|slice| declared_slices.contains(slice)));
        }
    }

    #[test]
    fn author_catalog_rejects_duplicate_style_scopes() {
        let mut manifests = embedded_author_manifests().expect("embedded manifests");
        assert!(manifests.len() >= 2);
        let duplicate_scope = manifests[0].content.style_scope.clone();
        manifests[1].content.style_scope = duplicate_scope;

        assert_eq!(
            ComponentAuthorCatalog::default().replace_all(manifests),
            Err(ComponentAuthoringError::DuplicateStyleScope)
        );

        let mut prefixed = embedded_author_manifests().expect("embedded manifests");
        prefixed[1].content.style_scope = format!("{}--foreign", prefixed[0].content.style_scope);
        assert_eq!(
            ComponentAuthorCatalog::default().replace_all(prefixed),
            Err(ComponentAuthoringError::DuplicateStyleScope)
        );
    }

    #[test]
    fn build_discovered_author_manifests_are_sorted_unique_and_release_valid() {
        let manifests = embedded_author_manifests().expect("embedded author manifests");
        assert!(!manifests.is_empty());
        for retired in [
            "yichen.journal",
            "yichen.entry_wordbook",
            "yichen.music_player",
            "yichen.video_player",
            "yichen.text_generation",
            "yichen.wordbook",
        ] {
            assert!(
                !manifests
                    .iter()
                    .any(|manifest| manifest.component_id == retired),
                "retired author {retired} must not be production-discovered"
            );
        }
        assert!(
            manifests
                .windows(2)
                .all(|pair| pair[0].component_id < pair[1].component_id)
        );
        for manifest in manifests {
            manifest.validate().expect("release-valid author manifest");
            compile_author_manifest(&manifest).expect("compilable runtime manifest");
        }
    }

    #[test]
    fn every_author_schema_reference_is_embedded_once() {
        let manifests = embedded_author_manifests().expect("embedded author manifests");
        let schemas = embedded_author_schema_values().expect("embedded author schemas");
        let referenced = manifests
            .iter()
            .flat_map(|manifest| {
                manifest
                    .content
                    .content_tools
                    .iter()
                    .flat_map(|tool| {
                        [
                            (manifest.component_id.clone(), tool.input_schema_ref.clone()),
                            (
                                manifest.component_id.clone(),
                                tool.output_schema_ref.clone(),
                            ),
                        ]
                    })
                    .chain([(
                        manifest.component_id.clone(),
                        manifest.instance_rules.status_summary.schema_ref.clone(),
                    )])
                    .collect::<Vec<_>>()
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            schemas
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            referenced
        );
    }

    #[test]
    fn every_embedded_author_status_schema_is_strict_and_manifest_aligned() {
        let manifests = embedded_author_manifests().expect("embedded author manifests");
        let schemas = embedded_author_schema_values().expect("embedded author schemas");
        for manifest in manifests {
            let schema = schemas
                .get(&(
                    manifest.component_id.clone(),
                    manifest.instance_rules.status_summary.schema_ref.clone(),
                ))
                .expect("status schema");
            crate::status::validate_author_status_schema(&manifest, schema)
                .expect("strict executable status schema");
        }
    }

    #[test]
    fn catalog_exposes_only_compatible_styles_for_each_runtime_view() {
        let manifest = system_journal_author_manifest();
        let mut catalog = ComponentAuthorCatalog::default();
        catalog
            .replace_all(vec![manifest.clone()])
            .expect("catalog");
        let window_view = runtime_view_id(
            &manifest,
            &manifest.content.surfaces[0],
            ComponentViewKind::Window,
        );
        assert!(
            catalog
                .resolve_style(
                    "yichen.journal",
                    &window_view,
                    "yichen.journal.style.reading_card",
                )
                .is_ok()
        );
        let full_page_view = runtime_view_id(
            &manifest,
            &manifest.content.surfaces[0],
            ComponentViewKind::FullPage,
        );
        assert_eq!(
            catalog
                .resolve_style(
                    "yichen.journal",
                    &full_page_view,
                    "yichen.journal.style.reading_card",
                )
                .expect_err("window-only style"),
            ComponentAuthoringError::StyleUnsupportedForView
        );
    }

    #[test]
    fn author_catalog_declares_the_journal_full_page_writing_desk_projection() {
        let manifest = system_journal_author_manifest();
        let raw = journal_runtime_catalog();
        let mut authors = ComponentAuthorCatalog::default();
        authors.replace_all(vec![manifest]).expect("author catalog");
        let enriched = authors.enrich_snapshot(raw).expect("enriched catalog");
        let journal = enriched
            .components
            .iter()
            .find(|component| component.component_id == "yichen.journal")
            .expect("journal summary");
        let window = journal
            .views
            .iter()
            .find(|view| view.kind == ComponentViewKind::Window)
            .expect("window view");
        let full_page = journal
            .views
            .iter()
            .find(|view| view.kind == ComponentViewKind::FullPage)
            .expect("full-page view");
        assert_eq!(window.surface_id, full_page.surface_id);
        assert_eq!(
            full_page.default_viewport_style_id,
            "yichen.journal.style.writing_desk"
        );
        assert_eq!(
            journal.default_viewport_style_id,
            "yichen.journal.style.quick_capture"
        );
    }

    #[test]
    fn default_style_selects_the_default_surface_independent_of_array_order() {
        let mut manifest = system_journal_author_manifest();
        let mut secondary_surface = manifest.content.surfaces[0].clone();
        secondary_surface.surface_id = "yichen.journal.surface.secondary".to_owned();
        manifest
            .content
            .surfaces
            .insert(0, secondary_surface.clone());

        let mut secondary_style = manifest.viewport_styles.profiles[0].clone();
        secondary_style.style_profile_id = "yichen.journal.style.secondary_default".to_owned();
        secondary_style.target_surface_id = secondary_surface.surface_id.clone();
        secondary_style.host_kinds = vec![ComponentViewKind::FullPage, ComponentViewKind::Window];
        manifest
            .viewport_styles
            .profiles
            .push(secondary_style.clone());
        manifest.viewport_styles.default_style_id = secondary_style.style_profile_id.clone();
        manifest.viewport_styles.surface_defaults.extend([
            yichen_contracts::ComponentSurfaceStyleDefault {
                surface_id: secondary_surface.surface_id.clone(),
                host_kind: ComponentViewKind::FullPage,
                style_profile_id: secondary_style.style_profile_id.clone(),
            },
            yichen_contracts::ComponentSurfaceStyleDefault {
                surface_id: secondary_surface.surface_id.clone(),
                host_kind: ComponentViewKind::Window,
                style_profile_id: secondary_style.style_profile_id.clone(),
            },
        ]);
        manifest.validate().expect("two-surface author manifest");

        let expected_view =
            runtime_view_id(&manifest, &secondary_surface, ComponentViewKind::Window);
        let original_summary = journal_runtime_catalog()
            .components
            .into_iter()
            .find(|component| component.component_id == manifest.component_id)
            .expect("journal summary");
        let mut first_order = original_summary.clone();
        apply_author_summary(&mut first_order, &manifest).expect("first order");

        manifest.content.surfaces.reverse();
        let mut reversed_order = original_summary;
        apply_author_summary(&mut reversed_order, &manifest).expect("reversed order");

        assert_eq!(first_order.default_view_id, expected_view);
        assert_eq!(reversed_order.default_view_id, expected_view);
        assert_eq!(
            reversed_order.default_viewport_style_id,
            secondary_style.style_profile_id
        );
    }

    #[test]
    fn author_catalog_exposes_an_immutable_manifest_lookup() {
        let manifest = system_journal_author_manifest();
        let mut catalog = ComponentAuthorCatalog::default();
        catalog
            .replace_all(vec![manifest.clone()])
            .expect("catalog");

        assert_eq!(
            catalog
                .manifest("yichen.journal")
                .map(|resolved| resolved.component_version.as_str()),
            Some(manifest.component_version.as_str())
        );
        assert!(catalog.manifest("yichen.legacy").is_none());
    }

    #[test]
    fn author_manifest_changes_invalidate_the_public_catalog_binding() {
        let raw = journal_runtime_catalog();
        let raw_binding = raw.catalog.clone();
        let manifest = system_journal_author_manifest();
        let mut catalog = ComponentAuthorCatalog::default();
        catalog
            .replace_all(vec![manifest.clone()])
            .expect("initial author catalog");
        let initial = catalog
            .enrich_snapshot(raw.clone())
            .expect("initial public catalog");

        let mut changed_style = manifest.clone();
        changed_style.viewport_styles.profiles[0].purpose =
            "A changed style purpose used to invalidate stale clients.".to_owned();
        catalog
            .replace_all(vec![changed_style])
            .expect("style update");
        let after_style = catalog
            .enrich_snapshot(raw.clone())
            .expect("style-updated public catalog");

        let mut changed_manifest = manifest;
        changed_manifest.summary =
            "A manifest-only change that is not projected onto the runtime summary.".to_owned();
        catalog
            .replace_all(vec![changed_manifest.clone()])
            .expect("manifest update");
        let after_manifest = catalog
            .enrich_snapshot(raw.clone())
            .expect("manifest-updated public catalog");
        catalog
            .replace_all(vec![changed_manifest])
            .expect("identical author reload");
        let after_identical_reload = catalog.enrich_snapshot(raw).expect("stable public catalog");

        assert_ne!(initial.catalog, raw_binding);
        assert_ne!(initial.catalog, after_style.catalog);
        assert_ne!(after_style.catalog, after_manifest.catalog);
        assert!(initial.catalog.generation < after_style.catalog.generation);
        assert!(after_style.catalog.generation < after_manifest.catalog.generation);
        assert_eq!(after_manifest.catalog, after_identical_reload.catalog);
    }
}
