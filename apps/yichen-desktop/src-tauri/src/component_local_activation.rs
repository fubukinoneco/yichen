//! Native-only preflight for the existing installed-component runtime.
//! Availability is captured afresh from assembled ports, never from a renderer
//! declaration, a second provider registry, or a cached ready flag.

use std::collections::{BTreeMap, BTreeSet};

use tauri::{AppHandle, Manager};
use yichen_components::{
    ComponentDependencyInventory, VerifiedComponentRuntimePackage, compile_author_manifest,
};
use yichen_contracts::{
    ComponentAuthorManifest, ComponentDependencyIssueKind, ComponentDependencyRequirement,
    ComponentToolRequirement, StandardTaskAction,
};
use yichen_mod_store::{RuntimeFeature, RuntimeOwnerIdentity, RuntimePackageMaterial};
use yichen_standard_tools as standard;

use crate::annotation_store::DesktopAnnotationStoreState;
use crate::auth::DesktopIdentityState;
use crate::component_llm_workbench::{
    COMPONENT_WORKBENCH_TASK_ADAPTER, DesktopComponentLlmWorkbenchState,
};
use crate::component_local_realm::{DesktopComponentLocalRealmState, prepare_realm_assets};
use crate::component_package_install::{
    ComponentRuntimeActivationContext, ComponentRuntimeActivationPort,
};
use crate::component_source_snapshot::validate_runtime_source_transition;
use crate::component_user_data::DesktopComponentUserDataState;
use crate::file_picker::DesktopFilePickerState;
use crate::llm_workbench::DesktopLlmWorkbenchState;
use crate::media_source::DesktopMediaSourceState;
use crate::private_tool_worker_assets::PrivateToolWorkerAssets;
use crate::resource_save::DesktopResourceSaveState;
use crate::workbench_assets::DesktopWorkbenchAssetState;

const INVALID: &str = "mod_store.component_runtime_invalid";
const SCOPE_CHANGED: &str = "mod_store.component_runtime_scope_changed";
const HOST_UNAVAILABLE: &str = "component.local_bundle.host_unavailable";
const PROVIDER_UNAVAILABLE: &str = "component.native_provider_unavailable";
const FEATURE_DENIED: &str = "component.runtime_feature_denied";

pub(crate) struct NativeLocalComponentActivationPort {
    app: AppHandle,
    owner: RuntimeOwnerIdentity,
}

/// A projection for the fixed local bridge, not a new grant or provider seal.
/// The original package and database consent remain authoritative.
#[derive(Debug)]
pub(crate) struct LocalToolSupport {
    pub(crate) tool_requirements: Vec<ComponentToolRequirement>,
}

/// Process-local facts sampled once per preflight. None of these facts are
/// deserializable, persisted, or supplied by component/renderer code.
#[derive(Clone, Debug)]
struct NativeToolSnapshot {
    realm: bool,
    workbench: Result<(), &'static str>,
    user_data: bool,
    file_picker: bool,
    workbench_assets: bool,
    resource_save: bool,
    annotation_store: bool,
    media_source: bool,
}

impl NativeLocalComponentActivationPort {
    pub(crate) fn new(app: AppHandle, owner: RuntimeOwnerIdentity) -> Result<Self, &'static str> {
        owner.validate().map_err(|_| INVALID)?;
        Ok(Self { app, owner })
    }
}

impl ComponentRuntimeActivationPort for NativeLocalComponentActivationPort {
    fn validate_activation(
        &self,
        package: &VerifiedComponentRuntimePackage,
        approved_features: &[RuntimeFeature],
        context: &ComponentRuntimeActivationContext,
    ) -> Result<(), &'static str> {
        with_native_snapshot(&self.app, &self.owner, |snapshot| {
            validate_local_activation(package, approved_features, context, &self.owner, &snapshot)
                .map(|_| ())
        })
    }
}

/// Reused by local-surface admission as well as activation/cold source loading.
/// Call outside an identity session callback: this captures and fences its own
/// native scope. It deliberately never re-enters ComponentState/source/catalog.
pub(crate) fn derive_local_tool_support(
    app: &AppHandle,
    owner: &RuntimeOwnerIdentity,
    package: &VerifiedComponentRuntimePackage,
    approved_features: &[RuntimeFeature],
) -> Result<LocalToolSupport, &'static str> {
    with_native_snapshot(app, owner, |snapshot| {
        derive_tool_support(package, approved_features, &snapshot)
    })
}

fn with_native_snapshot<T>(
    app: &AppHandle,
    owner: &RuntimeOwnerIdentity,
    action: impl FnOnce(NativeToolSnapshot) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let identity = app
        .try_state::<DesktopIdentityState>()
        .ok_or(HOST_UNAVAILABLE)?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    require_owner(
        owner,
        &scope.native.owner_person_id,
        &scope.native.personal_workspace_id,
    )?;
    identity
        .check_interconnect_scope(&scope)
        .map_err(|_| SCOPE_CHANGED)?;
    let result = action(NativeToolSnapshot::capture(app, owner));
    // Also fence a failed preflight; a switched owner cannot inherit its facts.
    identity
        .check_interconnect_scope(&scope)
        .map_err(|_| SCOPE_CHANGED)?;
    result
}

fn require_owner(
    owner: &RuntimeOwnerIdentity,
    person_id: &str,
    workspace_id: &str,
) -> Result<(), &'static str> {
    owner.validate().map_err(|_| INVALID)?;
    if owner.person_id != person_id || owner.workspace_id != workspace_id {
        return Err(SCOPE_CHANGED);
    }
    Ok(())
}

impl NativeToolSnapshot {
    fn capture(app: &AppHandle, owner: &RuntimeOwnerIdentity) -> Self {
        let workbench_assets = app.try_state::<DesktopWorkbenchAssetState>().is_some();
        let workbench = if !workbench_assets
            || app
                .try_state::<DesktopComponentLlmWorkbenchState>()
                .is_none()
        {
            Err(PROVIDER_UNAVAILABLE)
        } else if let Some(workbench) = app.try_state::<DesktopLlmWorkbenchState>() {
            match workbench.readiness(&owner.person_id) {
                Some(readiness)
                    if readiness.person_id == owner.person_id
                        && readiness.available
                        && !readiness.manager_instance_ref.is_empty() =>
                {
                    Ok(())
                }
                Some(_) => Err("llm.workbench.runtime_unavailable"),
                // The original try_lock may be busy. This is not evidence that
                // the provider is absent and must not become a permanent fact.
                None => Err("llm.workbench.state_unavailable"),
            }
        } else {
            Err(PROVIDER_UNAVAILABLE)
        };
        Self {
            realm: cfg!(windows) && app.try_state::<DesktopComponentLocalRealmState>().is_some(),
            workbench,
            user_data: app.try_state::<DesktopComponentUserDataState>().is_some(),
            file_picker: app.try_state::<DesktopFilePickerState>().is_some(),
            workbench_assets,
            resource_save: app
                .try_state::<DesktopResourceSaveState>()
                .is_some_and(|state| state.is_available()),
            annotation_store: app.try_state::<DesktopAnnotationStoreState>().is_some(),
            media_source: app.try_state::<DesktopMediaSourceState>().is_some(),
        }
    }

    fn supports_package(&self, package_id: &str) -> bool {
        match package_id {
            standard::LLM_WORKBENCH_PACKAGE_ID => self.workbench.is_ok(),
            standard::COMPONENT_USER_DATA_PACKAGE_ID => self.user_data,
            standard::SYSTEM_FILE_PICKER_PACKAGE_ID => self.file_picker,
            standard::ANNOTATION_STORE_PACKAGE_ID => self.annotation_store,
            standard::VIDEO_PACKAGE_ID | standard::MUSIC_PACKAGE_ID => {
                self.realm && self.file_picker && self.media_source
            }
            _ => false,
        }
    }

    fn supports_feature(&self, package_id: &str, feature: &str) -> bool {
        if !self.supports_package(package_id) {
            return false;
        }
        match package_id {
            standard::LLM_WORKBENCH_PACKAGE_ID => matches!(
                feature,
                standard::LLM_WORKBENCH_SLICE_TASK_CANCEL
                    | standard::LLM_WORKBENCH_SLICE_TASK_GET
                    | standard::LLM_WORKBENCH_SLICE_TASK_LIST
                    | standard::LLM_WORKBENCH_SLICE_TASK_SUBMIT
                    | standard::LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_ACK
                    | standard::LLM_WORKBENCH_SLICE_TASK_TERMINAL_REPORT_PULL
            ),
            standard::COMPONENT_USER_DATA_PACKAGE_ID => matches!(
                feature,
                "user_data.list"
                    | "user_data.read"
                    | "user_data.atomic_replace"
                    | "user_data.delete"
            ),
            standard::SYSTEM_FILE_PICKER_PACKAGE_ID => match feature {
                standard::FILE_PICKER_SLICE_PREPARE_ASSET_REFERENCE => self.workbench_assets,
                standard::FILE_PICKER_SLICE_SAVE_RESOURCE_DATA => self.resource_save,
                standard::FILE_PICKER_SLICE_DIRECTORIES
                | standard::FILE_PICKER_SLICE_ENUMERATE
                | standard::FILE_PICKER_SLICE_FILES
                | standard::FILE_PICKER_SLICE_FILES_AND_DIRECTORIES
                | standard::FILE_PICKER_SLICE_MULTIPLE
                | standard::FILE_PICKER_SLICE_READ_BYTES
                | standard::FILE_PICKER_SLICE_RECURSIVE
                | standard::FILE_PICKER_SLICE_RELEASE
                | standard::FILE_PICKER_SLICE_RENEW
                | standard::FILE_PICKER_SLICE_SAVE_DESTINATION => true,
                _ => false,
            },
            standard::ANNOTATION_STORE_PACKAGE_ID => matches!(
                feature,
                standard::ANNOTATION_STORE_SLICE_RECORDS | standard::ANNOTATION_STORE_SLICE_CAS
            ),
            // This is the fixed scoped-protocol route only. Its runtime flag
            // still comes from author_load_started, and WindowsRealm::create
            // still performs the original per-controller security admission.
            standard::VIDEO_PACKAGE_ID => matches!(
                feature,
                standard::VIDEO_SLICE_PLAYBACK | standard::VIDEO_SLICE_SOURCE_LOCAL
            ),
            standard::MUSIC_PACKAGE_ID => matches!(
                feature,
                standard::MUSIC_SLICE_PLAYBACK | standard::MUSIC_SLICE_SOURCE_LOCAL
            ),
            _ => false,
        }
    }
}

fn validate_local_activation(
    package: &VerifiedComponentRuntimePackage,
    approved_features: &[RuntimeFeature],
    context: &ComponentRuntimeActivationContext,
    owner: &RuntimeOwnerIdentity,
    snapshot: &NativeToolSnapshot,
) -> Result<LocalToolSupport, &'static str> {
    context
        .expected
        .validate_for(&package.author_manifest().component_id)
        .map_err(|_| INVALID)?;
    match (&context.expected.previous_head, &context.previous_version) {
        (None, None) => {}
        (Some(head), Some(previous))
            if &previous.owner == owner
                && previous.material.component_id == head.component_id
                && previous.material.component_version == head.component_version
                && previous.material.version_digest == head.version_digest => {}
        _ => return Err(INVALID),
    }
    validate_runtime_source_transition(package, context.previous_version.as_ref())?;
    // Verified package closure is not proof of our compiled Worker bootstrap or
    // the local realm's supported single JS/CSS entry and image-byte closure.
    let _ = PrivateToolWorkerAssets::from_verified_runtime_package(package)?;
    let _ = prepare_realm_assets(package)?;
    derive_tool_support(package, approved_features, snapshot)
}

fn derive_tool_support(
    package: &VerifiedComponentRuntimePackage,
    approved_features: &[RuntimeFeature],
    snapshot: &NativeToolSnapshot,
) -> Result<LocalToolSupport, &'static str> {
    if !snapshot.realm {
        return Err(HOST_UNAVAILABLE);
    }
    let author = package.author_manifest();
    standard::validate_standard_tool_feature_declarations(&author.content.tool_requirements)
        .map_err(|_| "component.standard_tool_features_invalid")?;
    let material = RuntimePackageMaterial::from_verified_members(
        author,
        &package.metadata().package_id,
        package.version_digest().to_owned(),
        package.members(),
    )
    .map_err(|_| INVALID)?;
    material
        .validate_grants(approved_features)
        .map_err(|_| FEATURE_DENIED)?;
    validate_task_adapters(author)?;
    let runtime = compile_author_manifest(author)
        .map_err(|_| "component.author_manifest_compilation_failed")?;
    let definitions = standard::standard_component_dependencies();
    let approved = approved_features.iter().collect::<BTreeSet<_>>();
    let mut entries = Vec::new();
    for declaration in &author.content.tool_requirements {
        let canonical = standard::canonical_standard_tool_package_id(&declaration.package_id);
        let Some(definition) = definitions
            .iter()
            .find(|definition| definition.dependency_id == canonical)
        else {
            continue;
        };
        if !snapshot.supports_package(canonical) {
            continue;
        }
        let mut entry = definition.clone();
        // Alias compatibility changes lookup identity only, never stored
        // consent, requested features, or the original version requirement.
        entry.dependency_id = declaration.package_id.clone();
        entry.feature_slices.retain(|feature| {
            snapshot.supports_feature(canonical, feature)
                && declaration
                    .declared_feature_slices()
                    .any(|declared| declared == feature.as_str())
                && approved.contains(&RuntimeFeature {
                    package_id: declaration.package_id.clone(),
                    feature_slice: feature.clone(),
                })
        });
        retain_supported_combinations(canonical, &mut entry.feature_slices);
        entries.push(entry);
    }
    let available = entries
        .iter()
        .map(|entry| {
            (
                entry.dependency_id.as_str(),
                entry.feature_slices.as_slice(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let resolution = ComponentDependencyInventory::try_new(entries.clone())
        .map_err(|_| "component.dependency_inventory_invalid")?
        .resolve(&runtime)
        .map_err(|_| "component.dependency_inventory_invalid")?;
    if !resolution.ready {
        if resolution.issues.iter().any(|issue| {
            issue.requirement == ComponentDependencyRequirement::Required
                && standard::canonical_standard_tool_package_id(&issue.dependency_id)
                    == standard::LLM_WORKBENCH_PACKAGE_ID
        }) && let Err(reason) = snapshot.workbench
        {
            return Err(reason);
        }
        return Err(PROVIDER_UNAVAILABLE);
    }
    let unusable = resolution
        .issues
        .iter()
        .filter(|issue| issue.issue != ComponentDependencyIssueKind::MissingFeature)
        .map(|issue| issue.dependency_id.as_str())
        .collect::<BTreeSet<_>>();
    let tool_requirements: Vec<_> = author
        .content
        .tool_requirements
        .iter()
        .filter_map(|declaration| {
            if unusable.contains(declaration.package_id.as_str()) {
                return None;
            }
            let features = available.get(declaration.package_id.as_str())?;
            let mut projected = declaration.clone();
            projected
                .feature_slices
                .retain(|feature| features.contains(feature));
            projected
                .optional_feature_slices
                .retain(|feature| features.contains(feature));
            let has_features = projected.declared_feature_slices().next().is_some();
            has_features.then_some(projected)
        })
        .collect();
    // The fixed frontend authority binds only nonempty projections and rejects
    // duplicate canonical bindings. An unavailable optional alias is not one.
    let mut canonical_packages = BTreeSet::new();
    if tool_requirements.iter().any(|declaration| {
        !canonical_packages.insert(standard::canonical_standard_tool_package_id(
            &declaration.package_id,
        ))
    }) {
        return Err("component.standard_tool_manifest_invalid");
    }
    Ok(LocalToolSupport { tool_requirements })
}

fn retain_supported_combinations(package_id: &str, features: &mut Vec<String>) {
    match package_id {
        standard::ANNOTATION_STORE_PACKAGE_ID => {
            if !features
                .iter()
                .any(|feature| feature == standard::ANNOTATION_STORE_SLICE_RECORDS)
            {
                features.retain(|feature| feature != standard::ANNOTATION_STORE_SLICE_CAS);
            }
        }
        standard::VIDEO_PACKAGE_ID | standard::MUSIC_PACKAGE_ID => {
            let pair = if package_id == standard::VIDEO_PACKAGE_ID {
                [
                    standard::VIDEO_SLICE_PLAYBACK,
                    standard::VIDEO_SLICE_SOURCE_LOCAL,
                ]
            } else {
                [
                    standard::MUSIC_SLICE_PLAYBACK,
                    standard::MUSIC_SLICE_SOURCE_LOCAL,
                ]
            };
            if pair
                .iter()
                .any(|required| !features.iter().any(|feature| feature.as_str() == *required))
            {
                features.clear();
            }
        }
        _ => {}
    }
}

fn validate_task_adapters(author: &ComponentAuthorManifest) -> Result<(), &'static str> {
    if author.task_types.iter().any(|declaration| {
        declaration.owner_adapter != COMPONENT_WORKBENCH_TASK_ADAPTER
            || declaration
                .actions
                .iter()
                .any(|action| *action != StandardTaskAction::Cancel)
    }) {
        return Err("component.task_adapter_unavailable");
    }
    Ok(())
}

#[cfg(test)]
#[path = "component_local_activation_tests.rs"]
mod tests;
