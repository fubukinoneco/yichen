use std::collections::BTreeSet;
use std::sync::OnceLock;

use yichen_components::{
    ComponentAuthorCatalog, ComponentRegistrationCandidate, ComponentRegistry,
    compile_author_manifest,
};
use yichen_contracts::{
    ComponentAuthorManifest, ComponentAuthorRenderTarget, ComponentDependencyKind,
    ComponentDependencyRequirement, ComponentServiceMode, ComponentToolRequirement, ComponentWorkspaceApplicability,
    RemoteComponentStandardToolSupport, YichenToolExecutionMode, YichenToolPackage,
};
use yichen_standard_tools::{
    canonical_standard_tool_package_id, standard_component_dependencies, standard_tool_packages,
    validate_standard_tool_feature_declarations,
};

use super::{RemoteComponentStandardToolContext, RemoteComponentStandardToolOperation};
use crate::remote_component_instances::RemoteComponentService;

/// Constructed only by the trusted bundle composition from callbacks it bound
/// to the original frontend registry. This is not a client claim or a catalog.
pub(crate) struct RemoteComponentFrontendBindings {
    tool_ids: BTreeSet<String>,
}

/// Availability of the client's own native callbacks, never Host file access.
/// Canonical Host preparation is deliberately absent from this descriptor.
pub(crate) struct RemoteComponentClientFileBindings {
    tool_ids: BTreeSet<String>,
}

pub(crate) struct RemoteComponentClientMediaBindings {
    tool_ids: BTreeSet<String>,
}

impl RemoteComponentClientMediaBindings {
    pub(crate) fn from_bound_registered_tool_ids(tool_ids: &[String]) -> Result<Self, &'static str> {
        let allowed = yichen_standard_tools::component_local_media_tool_ids();
        let tool_ids = tool_ids.iter().cloned().collect::<BTreeSet<_>>();
        if tool_ids.iter().any(|id| !allowed.contains(&id.as_str())) {
            return Err("remote.component_client_media_binding_invalid");
        }
        Ok(Self { tool_ids })
    }

    pub(super) fn bound_features(&self, tool_id: &str) -> Option<&'static [&'static str]> {
        if !self.tool_ids.contains(tool_id) {
            return None;
        }
        use yichen_standard_tools as tools;
        match tool_id {
            tools::MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID | tools::MEDIA_PLAYER_RELEASE_REFERENCE_TOOL_ID =>
                Some(&[tools::MEDIA_PLAYER_SLICE_AUDIO, tools::MEDIA_PLAYER_SLICE_VIDEO,
                    tools::MEDIA_PLAYER_SLICE_SOURCE_REFERENCE]),
            tools::MUSIC_OPEN_LOCAL_TOOL_ID | tools::MUSIC_RELEASE_SOURCE_TOOL_ID =>
                Some(&[tools::MUSIC_SLICE_PLAYBACK, tools::MUSIC_SLICE_SOURCE_LOCAL]),
            tools::VIDEO_OPEN_LOCAL_TOOL_ID | tools::VIDEO_RELEASE_SOURCE_TOOL_ID =>
                Some(&[tools::VIDEO_SLICE_PLAYBACK, tools::VIDEO_SLICE_SOURCE_LOCAL]),
            _ => None,
        }
    }
}

impl RemoteComponentClientFileBindings {
    pub(crate) fn from_bound_registered_tool_ids(
        tool_ids: &[String],
    ) -> Result<Self, &'static str> {
        let package = registered_standard_tool_packages()
            .iter()
            .find(|package| {
                package.package_id == yichen_standard_tools::SYSTEM_FILE_PICKER_PACKAGE_ID
            })
            .ok_or("remote.component_client_file_binding_invalid")?;
        let tool_ids = tool_ids.iter().cloned().collect::<BTreeSet<_>>();
        if tool_ids.iter().any(|id| {
            id == yichen_standard_tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID
                || !package.tools.iter().any(|tool| tool.tool_id == *id)
        }) {
            return Err("remote.component_client_file_binding_invalid");
        }
        Ok(Self { tool_ids })
    }

    pub(super) fn contains(&self, tool_id: &str) -> bool {
        self.tool_ids.contains(tool_id)
    }
}

impl RemoteComponentFrontendBindings {
    pub(crate) fn from_bound_registered_tool_ids(
        tool_ids: &[String],
    ) -> Result<Self, &'static str> {
        let allowed = registered_standard_tool_packages()
            .iter()
            .flat_map(|package| package.tools.iter()
                .filter(|tool| tool.execution_mode == YichenToolExecutionMode::FrontendOnly)
                .map(|tool| tool.tool_id.clone()))
            .collect::<BTreeSet<_>>();
        let tool_ids = tool_ids.iter().cloned().collect::<BTreeSet<_>>();
        if tool_ids.iter().any(|tool_id| !allowed.contains(tool_id)) {
            return Err("remote.component_frontend_binding_invalid");
        }
        Ok(Self { tool_ids })
    }

    pub(super) fn bound_features(&self, tool_id: &str) -> Option<&'static [&'static str]> {
        if !self.tool_ids.contains(tool_id) {
            return None;
        }
        use yichen_standard_tools as tools;
        match tool_id {
            tools::MUSIC_CONTROL_TOOL_ID => Some(&[tools::MUSIC_SLICE_PLAYBACK]),
            tools::MUSIC_PARSE_LYRICS_TOOL_ID => Some(&[tools::MUSIC_SLICE_LYRICS_PARSE]),
            tools::MUSIC_SYNC_LYRICS_TOOL_ID => Some(&[tools::MUSIC_SLICE_LYRICS_SYNC]),
            tools::VIDEO_CONTROL_TOOL_ID => Some(&[tools::VIDEO_SLICE_PLAYBACK]),
            tools::VIDEO_PARSE_TIMED_TEXT_TOOL_ID => Some(&[
                tools::VIDEO_SLICE_SUBTITLE_PARSE, tools::VIDEO_SLICE_DANMAKU_PARSE]),
            tools::VIDEO_SET_OVERLAY_TOOL_ID => Some(&[
                tools::VIDEO_SLICE_SUBTITLE_OVERLAY, tools::VIDEO_SLICE_DANMAKU_OVERLAY]),
            _ => None,
        }
    }
}

impl RemoteComponentService {
    /// The only registered-schema / manifest / bound-adapter intersection.
    /// Projection consumers must use this result, not the candidate predicate.
    pub(crate) fn standard_tool_support(
        &self,
        component_id: &str,
        context: &RemoteComponentStandardToolContext<'_>,
    ) -> Result<RemoteComponentStandardToolSupport, &'static str> {
        context.verify_source()?;
        let author = self
            .authors
            .manifest(component_id)
            .ok_or("remote.component_unavailable")?;
        validate_standard_tool_feature_declarations(&author.content.tool_requirements)
            .map_err(|_| "remote.component_standard_tool_features_invalid")?;
        let catalog = self
            .registry
            .snapshot()
            .map_err(|_| "remote.component_catalog_unavailable")?;
        let registered = self
            .registry
            .resolve(&catalog.catalog, component_id)
            .map_err(|_| "remote.component_catalog_unavailable")?;
        let exact_source =
            compile_author_manifest(author).is_ok_and(|manifest| manifest == registered.manifest);
        let dependencies_ready = self
            .dependencies
            .resolve(&registered.manifest)
            .is_ok_and(|resolution| resolution.ready);
        let packages = registered_standard_tool_packages();
        let definitions = standard_component_dependencies();
        let mut supported_tool_ids = BTreeSet::new();
        let mut missing_feature_slices = BTreeSet::new();
        let mut missing_required = false;
        for requirement in &author.content.tool_requirements {
            let declared = requirement.declared_feature_slices().collect::<Vec<_>>();
            let package_id = canonical_standard_tool_package_id(&requirement.package_id);
            let package = packages
                .iter()
                .find(|package| package.package_id == package_id);
            let mut bound_slices = BTreeSet::new();
            if let Some(package) = package {
                let pure_frontend = package
                    .tools
                    .iter()
                    .all(|tool| tool.execution_mode == YichenToolExecutionMode::FrontendOnly);
                let frontend_bound = pure_frontend
                    && context.frontend.is_some_and(|frontend| {
                        package
                            .tools
                            .iter()
                            .all(|tool| frontend.tool_ids.contains(&tool.tool_id))
                    });
                if frontend_bound {
                    supported_tool_ids
                        .extend(package.tools.iter().map(|tool| tool.tool_id.clone()));
                    if let Some(definition) = definitions.iter()
                        .find(|definition| definition.dependency_id == package_id)
                    {
                        bound_slices.extend(definition.feature_slices.iter()
                            .map(String::as_str)
                            .filter(|known| declared.contains(known)));
                    }
                } else {
                    for tool in &package.tools {
                        if let Some(features) = RemoteComponentStandardToolOperation::bound_features(
                            &tool.tool_id,
                            context,
                        ) {
                            if package_id == yichen_standard_tools::LLM_WORKBENCH_PACKAGE_ID
                                && (author.task_types.is_empty() || author.task_types.iter().any(|task_type| {
                                    task_type.owner_adapter != crate::component_llm_workbench::COMPONENT_WORKBENCH_TASK_ADAPTER
                                        || task_type.actions.iter().any(|action| *action != yichen_contracts::StandardTaskAction::Cancel)
                                }))
                            {
                                continue;
                            }
                            let declared = declared_bound_features(
                                package_id,
                                &tool.tool_id,
                                features,
                                &declared,
                            );
                            if !declared.is_empty() {
                                supported_tool_ids.insert(tool.tool_id.clone());
                                bound_slices.extend(declared);
                            }
                        }
                    }
                }
            }
            for feature in declared {
                if !bound_slices.contains(feature) {
                    missing_feature_slices.insert(format!("{package_id}:{feature}"));
                }
            }
            missing_required |= required_slices_missing(requirement, &bound_slices);
        }
        let ready = registered.enabled
            && exact_source
            && dependencies_ready
            && author_is_projection_candidate(author)
            && !missing_required;
        let support = RemoteComponentStandardToolSupport {
            contract_version: 1,
            component_id: component_id.to_owned(),
            ready,
            supported_tool_ids: supported_tool_ids.into_iter().collect(),
            missing_feature_slices: missing_feature_slices.into_iter().collect(),
        };
        support
            .validate()
            .map_err(|_| "remote.component_support_invalid")?;
        Ok(support)
    }
}

fn registered_standard_tool_packages() -> &'static [YichenToolPackage] {
    static PACKAGES: OnceLock<Vec<YichenToolPackage>> = OnceLock::new();
    PACKAGES.get_or_init(standard_tool_packages)
}

fn required_slices_missing(
    requirement: &ComponentToolRequirement,
    bound: &BTreeSet<&str>,
) -> bool {
    requirement.requirement == ComponentDependencyRequirement::Required
        && requirement.feature_slices.iter().any(|core| !bound.contains(core.as_str()))
}

fn declared_bound_features(
    package_id: &str,
    tool_id: &str,
    bound: &'static [&'static str],
    declared: &[impl AsRef<str>],
) -> Vec<&'static str> {
    let features = bound
        .iter()
        .copied()
        .filter(|feature| declared.iter().any(|slice| slice.as_ref() == *feature))
        .collect::<Vec<_>>();
    // Picker modes are alternatives, not simultaneous prerequisites. The
    // scoped client provider still enforces the original typed request.
    let local_file_tool = package_id == yichen_standard_tools::SYSTEM_FILE_PICKER_PACKAGE_ID
        && tool_id != yichen_standard_tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID;
    let local_media_tool = package_id == yichen_standard_tools::MEDIA_PLAYER_PACKAGE_ID
        && matches!(tool_id, yichen_standard_tools::MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID
            | yichen_standard_tools::MEDIA_PLAYER_RELEASE_REFERENCE_TOOL_ID)
        && features.contains(&yichen_standard_tools::MEDIA_PLAYER_SLICE_SOURCE_REFERENCE)
        && features.iter().any(|feature| matches!(*feature,
            yichen_standard_tools::MEDIA_PLAYER_SLICE_AUDIO | yichen_standard_tools::MEDIA_PLAYER_SLICE_VIDEO));
    if local_file_tool || local_media_tool || features.len() == bound.len() {
        features
    } else {
        Vec::new()
    }
}

pub(in crate::remote_component_instances) fn author_is_projection_candidate(
    author: &ComponentAuthorManifest,
) -> bool {
    author.content.backend_capability_requirements.is_empty()
        && author
            .content
            .render_targets
            .iter()
            .all(|target| matches!(target, ComponentAuthorRenderTarget::HostBuiltin { .. }))
        && compile_author_manifest(author).is_ok_and(|manifest| {
            manifest
                .dependencies
                .iter()
                .all(|dependency| dependency.kind == ComponentDependencyKind::StandardTool)
        })
}

/// Runtime-only metadata projection. The original registration and author
/// declaration remain unchanged and are checked again by the support producer.
pub(in crate::remote_component_instances) fn network_registry(
    source: &ComponentRegistry,
    authors: &ComponentAuthorCatalog,
) -> Result<ComponentRegistry, &'static str> {
    let snapshot = source
        .snapshot()
        .map_err(|_| "remote.component_catalog_invalid")?;
    let mut candidates = Vec::new();
    for component in snapshot.components {
        let registered = source
            .resolve(&snapshot.catalog, &component.component_id)
            .map_err(|_| "remote.component_catalog_invalid")?;
        let Some(author) = authors.manifest(&component.component_id) else {
            continue;
        };
        validate_standard_tool_feature_declarations(&author.content.tool_requirements)
            .map_err(|_| "remote.component_standard_tool_features_invalid")?;
        if !author_is_projection_candidate(author)
            || !compile_author_manifest(author)
                .is_ok_and(|manifest| manifest == registered.manifest)
        {
            continue;
        }
        let mut manifest = registered.manifest;
        manifest.service_mode = ComponentServiceMode::WorkspaceService;
        if manifest.workspace_applicability == ComponentWorkspaceApplicability::PersonalOnly {
            manifest.workspace_applicability = ComponentWorkspaceApplicability::Universal;
        }
        candidates.push(ComponentRegistrationCandidate {
            manifest,
            source: registered.source,
            enabled: registered.enabled,
        });
    }
    let mut registry = ComponentRegistry::default();
    registry
        .replace_all(candidates)
        .map_err(|_| "remote.component_catalog_invalid")?;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_components::{ComponentRegistrationSource, embedded_author_manifests};

    #[test]
    fn frontend_bindings_only_accept_bound_tools_from_original_pure_frontend_packages() {
        let pure = registered_standard_tool_packages()
            .iter()
            .filter(|package| {
                package
                    .tools
                    .iter()
                    .all(|tool| tool.execution_mode == YichenToolExecutionMode::FrontendOnly)
            })
            .flat_map(|package| package.tools.iter().map(|tool| tool.tool_id.clone()))
            .collect::<Vec<_>>();
        assert!(!pure.is_empty());
        assert!(RemoteComponentFrontendBindings::from_bound_registered_tool_ids(&pure).is_ok());
        for denied in [
            "yichen.workbench.task_submit",
            "yichen.media_player.playback",
            "yichen.system_file_picker.select",
            "unregistered.tool",
        ] {
            assert!(
                RemoteComponentFrontendBindings::from_bound_registered_tool_ids(&[
                    denied.to_owned()
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn client_file_availability_cannot_bind_a_host_prepare_or_unregistered_tool() {
        let tools = registered_standard_tool_packages()
            .iter()
            .find(|package| {
                package.package_id == yichen_standard_tools::SYSTEM_FILE_PICKER_PACKAGE_ID
            })
            .unwrap()
            .tools
            .iter()
            .filter(|tool| {
                tool.tool_id != yichen_standard_tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID
            })
            .map(|tool| tool.tool_id.clone())
            .collect::<Vec<_>>();
        let client =
            RemoteComponentClientFileBindings::from_bound_registered_tool_ids(&tools).unwrap();
        assert!(tools.iter().all(|id| client.contains(id)));
        for denied in [
            yichen_standard_tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID,
            yichen_standard_tools::MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID,
            "owner.file_read",
            "unregistered.tool",
        ] {
            assert!(
                RemoteComponentClientFileBindings::from_bound_registered_tool_ids(&[
                    denied.to_owned()
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn client_media_availability_is_only_the_bound_local_callbacks_and_declared_kind() {
        use yichen_standard_tools as tools;
        let ids = tools::component_local_media_tool_ids()
            .iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let media = RemoteComponentClientMediaBindings::from_bound_registered_tool_ids(&ids).unwrap();
        assert_eq!(ids.len(), 6);
        assert!(ids.iter().all(|id| media.bound_features(id).is_some()));
        for denied in [tools::MUSIC_OPEN_NETWORK_TOOL_ID, tools::VIDEO_OPEN_NETWORK_TOOL_ID,
            tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID, "unregistered.tool"] {
            assert!(RemoteComponentClientMediaBindings::from_bound_registered_tool_ids(
                &[denied.to_owned()]).is_err());
            assert!(media.bound_features(denied).is_none());
        }
        let reference = media.bound_features(tools::MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID).unwrap();
        assert_eq!(declared_bound_features(tools::MEDIA_PLAYER_PACKAGE_ID,
            tools::MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID, reference,
            &[tools::MEDIA_PLAYER_SLICE_AUDIO.to_owned(), tools::MEDIA_PLAYER_SLICE_SOURCE_REFERENCE.to_owned()]),
            vec![tools::MEDIA_PLAYER_SLICE_AUDIO, tools::MEDIA_PLAYER_SLICE_SOURCE_REFERENCE]);
        assert!(declared_bound_features(tools::MEDIA_PLAYER_PACKAGE_ID,
            tools::MEDIA_PLAYER_OPEN_REFERENCE_TOOL_ID, reference,
            &[tools::MEDIA_PLAYER_SLICE_AUDIO.to_owned()]).is_empty());
        let music = media.bound_features(tools::MUSIC_OPEN_LOCAL_TOOL_ID).unwrap();
        assert_eq!(declared_bound_features(tools::MUSIC_PACKAGE_ID, tools::MUSIC_OPEN_LOCAL_TOOL_ID,
            music, &[tools::MUSIC_SLICE_PLAYBACK.to_owned(), tools::MUSIC_SLICE_SOURCE_LOCAL.to_owned(),
                tools::MUSIC_SLICE_SOURCE_NETWORK.to_owned()]),
            vec![tools::MUSIC_SLICE_PLAYBACK, tools::MUSIC_SLICE_SOURCE_LOCAL]);
        assert!(declared_bound_features(tools::MUSIC_PACKAGE_ID, tools::MUSIC_OPEN_LOCAL_TOOL_ID,
            music, &[tools::MUSIC_SLICE_PLAYBACK.to_owned()]).is_empty());
        let unbound = RemoteComponentClientMediaBindings::from_bound_registered_tool_ids(&[]).unwrap();
        assert!(ids.iter().all(|id| unbound.bound_features(id).is_none()));
    }

    #[test]
    fn pure_callbacks_in_mixed_media_packages_do_not_bind_native_or_provider_methods() {
        use yichen_standard_tools as tools;
        let ids = [tools::MUSIC_CONTROL_TOOL_ID, tools::MUSIC_PARSE_LYRICS_TOOL_ID,
            tools::MUSIC_SYNC_LYRICS_TOOL_ID, tools::VIDEO_CONTROL_TOOL_ID,
            tools::VIDEO_PARSE_TIMED_TEXT_TOOL_ID, tools::VIDEO_SET_OVERLAY_TOOL_ID]
            .map(str::to_owned);
        let frontend = RemoteComponentFrontendBindings::from_bound_registered_tool_ids(&ids).unwrap();
        assert_eq!(frontend.bound_features(tools::MUSIC_PARSE_LYRICS_TOOL_ID),
            Some(&[tools::MUSIC_SLICE_LYRICS_PARSE][..]));
        assert_eq!(frontend.bound_features(tools::VIDEO_PARSE_TIMED_TEXT_TOOL_ID),
            Some(&[tools::VIDEO_SLICE_SUBTITLE_PARSE, tools::VIDEO_SLICE_DANMAKU_PARSE][..]));
        assert!(ids.iter().all(|id| frontend.bound_features(id).is_some()));
        for denied in [tools::MUSIC_OPEN_LOCAL_TOOL_ID, tools::MUSIC_OPEN_NETWORK_TOOL_ID,
            tools::VIDEO_OPEN_LOCAL_TOOL_ID, tools::VIDEO_OPEN_NETWORK_TOOL_ID,
            tools::VIDEO_DANMAKU_FETCH_TOOL_ID] {
            assert!(RemoteComponentFrontendBindings::from_bound_registered_tool_ids(
                &[denied.to_owned()]).is_err());
            assert!(frontend.bound_features(denied).is_none());
        }
        let unbound = RemoteComponentFrontendBindings::from_bound_registered_tool_ids(&[]).unwrap();
        assert!(ids.iter().all(|id| unbound.bound_features(id).is_none()));
    }

    #[test]
    fn bound_adapters_cannot_supply_undeclared_slices_or_partial_mutation_prerequisites() {
        use yichen_standard_tools as tools;
        assert_eq!(
            declared_bound_features(
                tools::SYSTEM_FILE_PICKER_PACKAGE_ID,
                tools::SYSTEM_FILE_PICKER_TOOL_ID,
                &[
                    tools::FILE_PICKER_SLICE_FILES,
                    tools::FILE_PICKER_SLICE_DIRECTORIES,
                    tools::FILE_PICKER_SLICE_MULTIPLE
                ],
                &[tools::FILE_PICKER_SLICE_FILES.to_owned()]
            ),
            vec![tools::FILE_PICKER_SLICE_FILES]
        );
        assert!(
            declared_bound_features(
                tools::ANNOTATION_STORE_PACKAGE_ID,
                tools::ANNOTATION_STORE_UPSERT_TOOL_ID,
                &["annotation.records", "annotation.cas"],
                &["annotation.records".to_owned()]
            )
            .is_empty()
        );
        assert_eq!(
            declared_bound_features(
                tools::ANNOTATION_STORE_PACKAGE_ID,
                tools::ANNOTATION_STORE_UPSERT_TOOL_ID,
                &["annotation.records", "annotation.cas"],
                &["annotation.records".to_owned(), "annotation.cas".to_owned()]
            ),
            vec!["annotation.records", "annotation.cas"]
        );
        assert!(
            declared_bound_features(
                tools::SYSTEM_FILE_PICKER_PACKAGE_ID,
                tools::SYSTEM_FILE_PICKER_PREPARE_ASSET_TOOL_ID,
                &[tools::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE],
                &[tools::FILE_PICKER_SLICE_FILES.to_owned()]
            )
            .is_empty()
        );
    }

    #[test]
    fn optional_media_sources_do_not_block_real_local_core_or_advertise_unbound_callbacks() {
        use yichen_standard_tools as tools;
        let frontend_ids = [tools::MUSIC_CONTROL_TOOL_ID, tools::MUSIC_PARSE_LYRICS_TOOL_ID,
            tools::MUSIC_SYNC_LYRICS_TOOL_ID, tools::VIDEO_CONTROL_TOOL_ID,
            tools::VIDEO_PARSE_TIMED_TEXT_TOOL_ID, tools::VIDEO_SET_OVERLAY_TOOL_ID]
            .map(str::to_owned);
        let frontend = RemoteComponentFrontendBindings::from_bound_registered_tool_ids(&frontend_ids).unwrap();
        let local_ids = tools::component_local_media_tool_ids().iter()
            .map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let local = RemoteComponentClientMediaBindings::from_bound_registered_tool_ids(&local_ids).unwrap();
        let authors = embedded_author_manifests().unwrap();
        for (component, package_id) in [("yichen.music_player", tools::MUSIC_PACKAGE_ID),
            ("yichen.video_player", tools::VIDEO_PACKAGE_ID)] {
            let requirement = authors.iter().find(|author| author.component_id == component).unwrap()
                .content.tool_requirements.iter().find(|requirement| requirement.package_id == package_id).unwrap();
            let declared = requirement.declared_feature_slices().collect::<Vec<_>>();
            let package = registered_standard_tool_packages().iter()
                .find(|package| package.package_id == package_id).unwrap();
            let mut bound = BTreeSet::new();
            for tool in &package.tools {
                if let Some(features) = frontend.bound_features(&tool.tool_id)
                    .or_else(|| local.bound_features(&tool.tool_id)) {
                    bound.extend(declared_bound_features(package_id, &tool.tool_id, features, &declared));
                }
            }
            assert!(!required_slices_missing(requirement, &bound));
            assert!(requirement.optional_feature_slices.iter().all(|optional| !bound.contains(optional.as_str())));
            bound.remove(requirement.feature_slices[0].as_str());
            assert!(required_slices_missing(requirement, &bound));
        }
        for tool in [tools::MUSIC_OPEN_NETWORK_TOOL_ID, tools::VIDEO_OPEN_NETWORK_TOOL_ID,
            tools::VIDEO_DANMAKU_FETCH_TOOL_ID] {
            assert!(frontend.bound_features(tool).is_none());
            assert!(local.bound_features(tool).is_none());
        }
    }

    #[test]
    fn unknown_optional_slices_cannot_enter_the_pure_frontend_projection() {
        let mut author = embedded_author_manifests().unwrap().into_iter()
            .find(|author| author.component_id == "yichen.journal").unwrap();
        author.content.tool_requirements.iter_mut()
            .find(|requirement| requirement.package_id == yichen_standard_tools::TEXT_EDITOR_PACKAGE_ID).unwrap()
            .optional_feature_slices.push("text.unknown".to_owned());
        let manifest = compile_author_manifest(&author).unwrap();
        let mut source = ComponentRegistry::default();
        source.replace_all(vec![ComponentRegistrationCandidate {
            source: ComponentRegistrationSource::SystemRelease {
                release_id: "unknown-feature-fixture".to_owned(),
                provider_id: manifest.provider_id.clone(),
            }, manifest, enabled: true,
        }]).unwrap();
        let mut authors = ComponentAuthorCatalog::default();
        authors.replace_all(vec![author]).unwrap();
        assert!(matches!(network_registry(&source, &authors),
            Err("remote.component_standard_tool_features_invalid")));
    }

    #[test]
    fn network_projection_does_not_modify_the_original_local_registration_or_author() {
        let author = embedded_author_manifests()
            .unwrap()
            .into_iter()
            .find(|author| author.component_id == "yichen.entry_wordbook")
            .unwrap();
        assert_eq!(
            author.instance_rules.service_mode,
            ComponentServiceMode::LocalOnly
        );
        let manifest = compile_author_manifest(&author).unwrap();
        let mut source = ComponentRegistry::default();
        source
            .replace_all(vec![ComponentRegistrationCandidate {
                source: ComponentRegistrationSource::SystemRelease {
                    release_id: "standard-tools-projection-fixture".to_owned(),
                    provider_id: manifest.provider_id.clone(),
                },
                manifest,
                enabled: true,
            }])
            .unwrap();
        let mut authors = ComponentAuthorCatalog::default();
        authors.replace_all(vec![author.clone()]).unwrap();
        let projected = network_registry(&source, &authors).unwrap();
        assert_eq!(
            source.snapshot().unwrap().components[0].service_mode,
            ComponentServiceMode::LocalOnly
        );
        assert_eq!(authors.manifest(&author.component_id).unwrap(), &author);
        assert_eq!(
            projected.snapshot().unwrap().components[0].service_mode,
            ComponentServiceMode::WorkspaceService
        );
        assert_eq!(
            source.snapshot().unwrap().components[0].workspace_applicability,
            ComponentWorkspaceApplicability::PersonalOnly
        );
        assert_eq!(
            projected.snapshot().unwrap().components[0].workspace_applicability,
            ComponentWorkspaceApplicability::Universal
        );
        assert_eq!(
            source.snapshot().unwrap().components[0].component_version,
            projected.snapshot().unwrap().components[0].component_version
        );
    }
}
