use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use yichen_components::{
    COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE, ComponentAuthorCatalog, ComponentDependencyInventory,
    ComponentInstanceManager, ComponentInstanceManagerErrorKind,
    ComponentInstancePersistenceRecord, ComponentInstancePersonSnapshot,
    ComponentInstanceRestoreRejectionReason, ComponentRegistrationCandidate,
    ComponentRegistrationSource, ComponentRegistry, ComponentStatusProjectionErrorKind,
    ComponentViewBindingErrorKind, ComponentViewBindingManager, TrustedComponentInstanceContext,
    TrustedComponentViewContext, compile_author_manifest, embedded_author_manifests,
    validate_author_component_status,
};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ComponentAuthorManifest, ComponentCatalogRequest,
    ComponentCatalogSnapshot, ComponentContentGetRequest, ComponentContentPatchRejectRequest,
    ComponentContentPublishRequest, ComponentContentState, ComponentInstanceCommandAckRequest,
    ComponentInstanceCommandAckResult, ComponentInstanceCommandPullRequest,
    ComponentInstanceCommandPullResult, ComponentInstanceControlAction,
    ComponentInstanceControlRequest, ComponentInstanceControlResult,
    ComponentInstanceCreateRequest, ComponentInstanceCreateResult, ComponentInstanceListRequest,
    ComponentInstanceListResult, ComponentInstanceMetadataUpdateRequest,
    ComponentInstanceMetadataUpdateResult, ComponentInstancePersistence, ComponentInstancePolicy,
    ComponentInstanceRecord, ComponentInstanceScope, ComponentInstanceState,
    ComponentInstanceStatusGetRequest, ComponentInstanceStatusPublishRequest,
    ComponentViewActivateRequest, ComponentViewBinding, ComponentViewReleaseRequest,
    INSTANCE_RUNTIME_CONTRACT_VERSION, InstanceAccessRequest, InstanceCreateDisposition,
    InstanceCreateRequest, InstanceListRequest, InstanceOwnerKind, InstanceRevisionRequest,
    InstanceRuntimeEntry, InstanceStatusDraft, InstanceStatusPublishRequest, YichenDiagnosticCode,
};
use yichen_instance_runtime::{InstanceRuntime, InstanceRuntimeErrorKind};
use yichen_standard_tools::{canonical_standard_tool_package_id, standard_component_dependencies};

use crate::component_activation::{
    ComponentActivation, ComponentActivationItem, ComponentActivationListRequest,
    ComponentActivationProjection, ComponentActivationSetRequest,
};
use crate::component_commands::ComponentInstanceCommandService;
use crate::component_content::{ComponentContentService, ComponentContentStore};
use crate::component_instance_persistence::ComponentInstanceMetadataStore;
use crate::component_source_snapshot::{
    ComponentInstanceSourceBinding, ComponentSourceSnapshot, DesktopComponentSourceState,
};
use crate::diagnostics::DesktopDiagnosticsState;
use crate::ipc::{random_hex, unix_time_ms};

pub const COMPONENT_CATALOG_COMMAND: &str = "component.catalog";
pub const COMPONENT_INSTANCE_CREATE_COMMAND: &str = "component.instance_create";
pub const COMPONENT_INSTANCE_LIST_COMMAND: &str = "component.instance_list";
pub const COMPONENT_INSTANCE_CONTROL_COMMAND: &str = "component.instance_control";
pub const COMPONENT_INSTANCE_METADATA_UPDATE_COMMAND: &str = "component.instance_metadata_update";
pub const COMPONENT_INSTANCE_STATUS_GET_COMMAND: &str = "component.instance_status_get";
pub const COMPONENT_INSTANCE_STATUS_PUBLISH_COMMAND: &str = "component.instance_status_publish";
pub const COMPONENT_VIEW_ACTIVATE_COMMAND: &str = "component.view_activate";
pub const COMPONENT_VIEW_RELEASE_COMMAND: &str = "component.view_release";
pub const COMPONENT_CONTENT_GET_COMMAND: &str = "component.content_get";
pub const COMPONENT_CONTENT_PUBLISH_COMMAND: &str = "component.content_publish";
pub const COMPONENT_CONTENT_PATCH_REJECT_COMMAND: &str = "component.content_patch_reject";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComponentInstanceCreateFailure {
    pub code: &'static str,
    pub max_instances: Option<usize>,
}

impl ComponentInstanceCreateFailure {
    const fn capacity(max_instances: usize) -> Self {
        Self {
            code: "component.instance_create_capacity_reached",
            max_instances: Some(max_instances),
        }
    }
}

impl From<&'static str> for ComponentInstanceCreateFailure {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            max_instances: None,
        }
    }
}

impl PartialEq<&str> for ComponentInstanceCreateFailure {
    fn eq(&self, other: &&str) -> bool {
        self.code == *other
    }
}

type InstanceRetirementSink =
    dyn Fn(&ComponentInstanceRecord) -> Result<(), &'static str> + Send + Sync;

pub struct DesktopComponentState {
    blank_projection: Mutex<Option<(String, String, Option<yichen_contracts::ComponentCatalogBinding>, Option<Arc<ComponentSourceSnapshot>>)>>,
    remote_instances: std::sync::Arc<crate::remote_component_instances::RemoteComponentService>,
    authors: ComponentAuthorCatalog,
    registry: ComponentRegistry,
    sources: DesktopComponentSourceState,
    instances: ComponentInstanceManager,
    runtime: InstanceRuntime,
    content: ComponentContentService,
    commands: ComponentInstanceCommandService,
    inspiration: crate::inspiration_owner::DesktopInspirationOwner,
    bindings: ComponentViewBindingManager,
    dependencies: ComponentDependencyInventory,
    metadata: Option<ComponentInstanceMetadataStore>,
    diagnostics: Option<DesktopDiagnosticsState>,
    // Loaded means the original metadata was partitioned, not that every
    // installed source is ready or every persisted instance was restored.
    loaded_scopes: Mutex<BTreeMap<String, String>>,
    dormant_records: Mutex<BTreeMap<String, Vec<ComponentInstancePersistenceRecord>>>,
    deferred_metadata_sources: Mutex<BTreeMap<String, BTreeMap<String, MetadataSourceDeferral>>>,
    private_tool_scope_owner: Arc<()>,
    instance_retirement_sink: OnceLock<Arc<InstanceRetirementSink>>,
    component_operation: RwLock<()>,
    metadata_operation: Mutex<()>,
    #[cfg(test)]
    restore_fail_after: Mutex<Option<usize>>,
}

/// Process-local evidence of an original Active/manifest authorization. It is
/// never reconstructed from a renderer declaration or persisted as a grant.
#[derive(Clone)]
pub(crate) struct ComponentToolLoanScope {
    owner: Arc<()>,
    person_id: String,
    workspace_id: String,
    component_id: String,
    component_version: String,
    instance_id: String,
    package_id: String,
    required_feature_slices: Vec<String>,
    submit_activation_generation: Option<u64>,
    source: Option<Arc<ComponentInstanceSourceBinding>>,
}

impl ComponentToolLoanScope {
    pub(crate) fn person_id(&self) -> &str {
        &self.person_id
    }
    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }
    pub(crate) fn component_id(&self) -> &str {
        &self.component_id
    }
    pub(crate) fn instance_id(&self) -> &str {
        &self.instance_id
    }
    pub(crate) fn package_id(&self) -> &str {
        &self.package_id
    }
}

struct PersistenceNormalization {
    records: Vec<ComponentInstancePersistenceRecord>,
    deferred: Vec<ComponentInstancePersistenceRecord>,
    deferrals: BTreeMap<String, MetadataSourceDeferral>,
    rejected: Vec<PersistencePolicyRejection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MetadataSourceDeferral {
    NotBound,
    Unavailable(&'static str),
    AuthorUnavailable,
    ComponentUnavailable,
}

impl MetadataSourceDeferral {
    fn cause_code(&self) -> &'static str {
        match self {
            Self::NotBound => "component.metadata_deferred.source_not_bound",
            Self::Unavailable(reason) => reason,
            Self::AuthorUnavailable => "component.metadata_deferred.author_unavailable",
            Self::ComponentUnavailable => "component.metadata_deferred.component_unavailable",
        }
    }
}

struct PersistencePolicyRejection {
    component_id: String,
    instance_id: String,
    cause_code: &'static str,
}

fn metadata_source_error_is_unavailable(error: &str) -> bool {
    matches!(
        error,
        "component.source_unavailable"
            | "component.source_integrity_mismatch"
            | "component.source_version_missing"
            | "component.source_effect_uncertain"
    )
}

fn metadata_source_error_is_scope_error(error: &str) -> bool {
    error.starts_with("identity.")
        || matches!(
            error,
            "component.source_context_mismatch"
                | "component.instance_context_mismatch"
                | "llm.workbench.identity_changed"
        )
}

fn defer_metadata_record(
    records: &mut Vec<ComponentInstancePersistenceRecord>,
    reasons: &mut BTreeMap<String, MetadataSourceDeferral>,
    record: ComponentInstancePersistenceRecord,
    reason: MetadataSourceDeferral,
) {
    reasons.insert(record.record.instance_id.clone(), reason);
    records.push(record);
}

fn standard_task_declaration<'a>(
    author: &'a ComponentAuthorManifest,
    task_type_id: Option<&str>,
) -> Result<Option<&'a yichen_contracts::StandardTaskTypeDeclaration>, &'static str> {
    let declaration = match (task_type_id, author.task_types.as_slice()) {
        (None, []) => return Ok(None),
        (None, [declaration]) => declaration,
        (Some(type_id), declarations) => declarations
            .iter()
            .find(|item| item.type_id == type_id)
            .ok_or("component.task_type_unknown")?,
        _ => return Err("component.task_type_required"),
    };
    if declaration.owner_adapter != crate::component_llm_workbench::COMPONENT_WORKBENCH_TASK_ADAPTER
        || declaration
            .actions
            .iter()
            .any(|action| *action != yichen_contracts::StandardTaskAction::Cancel)
    {
        return Err("component.task_adapter_unavailable");
    }
    Ok(Some(declaration))
}

/// Projection facts only. Each caller retains its original local or network guard.
pub(crate) fn standard_task_binding_for_author(
    author: &ComponentAuthorManifest,
    catalog: &yichen_contracts::ComponentCatalogBinding,
    native_principal_id: &str,
    workspace_id: &str,
    instance: &ComponentInstanceRecord,
    task_type_id: Option<&str>,
) -> Result<Option<yichen_contracts::StandardTaskProducerBinding>, &'static str> {
    let Some(declaration) = standard_task_declaration(author, task_type_id)? else {
        return Ok(None);
    };
    if instance.component_id != author.component_id {
        return Err("component.task_binding_invalid");
    }
    let binding = yichen_contracts::StandardTaskProducerBinding {
        schema_version: yichen_contracts::STANDARD_TASK_PROJECTION_VERSION,
        provider_id: author.component_id.clone(),
        type_id: declaration.type_id.clone(),
        type_version: declaration.type_version,
        owner_adapter: declaration.owner_adapter.clone(),
        principal_id: native_principal_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        source_id: workspace_id.to_owned(),
        component_id: author.component_id.clone(),
        component_version: author.component_version.clone(),
        instance_id: instance.instance_id.clone(),
        catalog: catalog.clone(),
    };
    binding
        .validate()
        .map_err(|_| "component.task_binding_invalid")?;
    Ok(Some(binding))
}

impl DesktopComponentState {
    #[cfg(test)]
    pub fn new() -> Result<Self, &'static str> {
        Self::build(None, None)
    }

    #[cfg(test)]
    pub(crate) fn with_test_local_catalog(
        author_manifests: Vec<ComponentAuthorManifest>,
    ) -> Result<Self, &'static str> {
        let mut host = Self::new()?;
        (host.authors, host.registry) = initialize_system_catalogs(author_manifests)?;
        Ok(host)
    }

    pub fn new_persistent(
        identities_root: PathBuf,
        diagnostics: DesktopDiagnosticsState,
    ) -> Result<Self, &'static str> {
        let metadata =
            ComponentInstanceMetadataStore::new(identities_root).inspect_err(|error| {
                let _ = diagnostics.record_with_context(
                    YichenDiagnosticCode::ComponentInitializationFailed,
                    None,
                    None,
                    None,
                    Some(error),
                );
            })?;
        Self::build(Some(metadata), Some(diagnostics.clone())).inspect_err(|error| {
            let code = component_startup_failure_code(error);
            let _ = diagnostics.record_with_context(code, None, None, None, Some(error));
        })
    }

    fn build(
        metadata: Option<ComponentInstanceMetadataStore>,
        diagnostics: Option<DesktopDiagnosticsState>,
    ) -> Result<Self, &'static str> {
        let author_manifests = embedded_author_manifests()
            .map_err(|_| "component.embedded_author_manifest_invalid")?;
        let (_, remote_registry) = initialize_system_catalogs(author_manifests.clone())?;
        let (authors, registry) = initialize_system_catalogs(author_manifests.clone())?;
        let dependencies = standard_component_dependencies();
        let dependencies = ComponentDependencyInventory::try_new(dependencies)
            .map_err(|_| "component.dependency_inventory_invalid")?;
        let remote_instances = std::sync::Arc::new(
            crate::remote_component_instances::RemoteComponentService::new(
                remote_registry,
                dependencies.clone(),
                author_manifests,
            )?,
        );
        let runtime = InstanceRuntime::default();
        let content =
            ComponentContentService::new(runtime.clone(), ComponentContentStore::default());
        let activation = metadata.as_ref().map_or_else(ComponentActivation::default, |store| {
            ComponentActivation::persistent(store.clone())
        });
        let commands = ComponentInstanceCommandService::with_activation(runtime.clone(), activation);
        Ok(Self {
            remote_instances,
            authors,
            registry,
            sources: DesktopComponentSourceState::default(),
            instances: ComponentInstanceManager::default(),
            runtime,
            content,
            commands,
            inspiration: crate::inspiration_owner::DesktopInspirationOwner::default(),
            bindings: ComponentViewBindingManager::default(),
            dependencies,
            metadata,
            diagnostics,
            loaded_scopes: Mutex::new(BTreeMap::new()),
            dormant_records: Mutex::new(BTreeMap::new()),
            deferred_metadata_sources: Mutex::new(BTreeMap::new()),
            private_tool_scope_owner: Arc::new(()),
            instance_retirement_sink: OnceLock::new(),
            blank_projection: Mutex::new(None),
            component_operation: RwLock::new(()),
            metadata_operation: Mutex::new(()),
            #[cfg(test)]
            restore_fail_after: Mutex::new(None),
        })
    }

    #[must_use]
    pub(crate) fn remote_instance_service(
        &self,
    ) -> std::sync::Arc<crate::remote_component_instances::RemoteComponentService> {
        std::sync::Arc::clone(&self.remote_instances)
    }

    #[must_use]
    pub fn runtime_service(&self) -> InstanceRuntime {
        self.runtime.clone()
    }

    #[must_use]
    pub(crate) fn instance_manager_service(&self) -> ComponentInstanceManager {
        self.instances.clone()
    }

    #[must_use]
    pub fn content_service(&self) -> ComponentContentService {
        self.content.clone()
    }

    #[must_use]
    pub fn command_service(&self) -> ComponentInstanceCommandService {
        self.commands.clone()
    }

    pub(crate) fn inspiration_owner(&self) -> &crate::inspiration_owner::DesktopInspirationOwner {
        &self.inspiration
    }

    pub(crate) fn inspiration_activation(&self, person_id: &str) -> Result<u64, &'static str> {
        self.commands.activation().require_enabled(person_id, crate::inspiration_owner::COMPONENT_ID)
    }

    pub(crate) fn inspiration_component_observation(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<serde_json::Value, &'static str> {
        // This callback can be reached while an original Task submission owns
        // the read gate. A queued activation writer must not block it in turn.
        let _operation = self.component_operation.try_read().map_err(|_| "component.operation_state_unavailable")?;
        let person = &scope.native.owner_person_id;
        let workspace = &scope.native.personal_workspace_id;
        let catalog = self.catalog_snapshot_for_scope(person, workspace)?;
        let component = catalog.components.iter().find(|item| item.component_id == crate::inspiration_owner::COMPONENT_ID);
        let Some(component) = component else { return Ok(serde_json::json!({"components": {}})); };
        let available = self.inspiration_activation(person).ok();
        let surfaces: Vec<_> = component.views.iter().filter_map(|view| {
            (view.kind == yichen_contracts::ComponentViewKind::FullPage
                && view.surface_id == crate::inspiration_owner::SURFACE_ID).then_some(view.surface_id.as_str())
        }).collect();
        let id = &component.component_id;
        Ok(serde_json::json!({"components": {(id): {
            "version": component.component_version, "surfaces": surfaces,
            "generation": available, "available": component.enabled && available.is_some(),
        }}}))
    }

    pub(crate) fn open_inspiration_projection(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope, requested_instance: Option<&str>,
    ) -> Result<(ComponentViewBinding, u64), &'static str> {
        let _operation = self.component_operation.read().map_err(|_| "component.operation_state_unavailable")?;
        let person = &scope.native.owner_person_id;
        let workspace = &scope.native.personal_workspace_id;
        self.ensure_person_loaded(person, workspace)?;
        let activation = self.inspiration_activation(person)?;
        let mut candidates = self.instances.observable_records_for_person(person)
            .map_err(|_| "inspiration.instance_unavailable")?.into_iter()
            .map(|entry| entry.record)
            .filter(|instance| instance.person_id == *person && instance.workspace_id == *workspace
                && instance.component_id == crate::inspiration_owner::COMPONENT_ID
                && instance.state == ComponentInstanceState::Active);
        let instance = if let Some(id) = requested_instance {
            candidates.find(|instance| instance.instance_id == id)
        } else {
            let primary: std::collections::BTreeSet<_> = self.bindings.list_active("desktop-personal")
                .map_err(|_| "inspiration.surface_unavailable")?.into_iter()
                .filter(|binding| binding.logical_desktop_id != ComponentViewBindingManager::SECONDARY_DESKTOP_ID)
                .map(|binding| binding.instance_id).collect();
            candidates.filter(|instance| primary.contains(&instance.instance_id))
                .max_by_key(|instance| (instance.created_at_unix_ms, instance.instance_id.clone()))
        }.ok_or("inspiration.instance_unavailable")?;
        if self.sources.instance_binding(&instance)?.is_some() { return Err("inspiration.instance_unavailable"); }
        let catalog = self.catalog_snapshot_for_scope(person, workspace)?;
        let component = catalog.components.iter().find(|component| component.enabled && component.component_id == instance.component_id
            && component.component_version == instance.component_version).ok_or("inspiration.instance_unavailable")?;
        let view = component.views.iter().find(|view| view.kind == yichen_contracts::ComponentViewKind::FullPage
            && view.surface_id == crate::inspiration_owner::SURFACE_ID).ok_or("inspiration.surface_unavailable")?;
        let style = self.authors.resolve_style(&instance.component_id, &view.view_id, &view.default_viewport_style_id)
            .map_err(|_| "inspiration.surface_unavailable")?;
        let binding = self.bindings.activate_secondary(&self.instances, &ComponentViewActivateRequest {
            instance_id: instance.instance_id.clone(), view_id: view.view_id.clone(), viewport_style_id: view.default_viewport_style_id.clone(),
            logical_desktop_id: ComponentViewBindingManager::SECONDARY_DESKTOP_ID.to_owned(), expected_instance_revision: instance.revision,
        }, &TrustedComponentViewContext { person_id: person.clone(), workspace_id: workspace.clone(), desktop_session_id: "desktop-personal".to_owned() }, &style)
            .map_err(|error| map_view_binding_error(error.kind()))?;
        Ok((binding, activation))
    }

    pub(crate) fn close_inspiration_projection(
        &self, scope: &crate::auth::AuthenticatedInterconnectScope, binding: &ComponentViewBinding,
    ) -> Result<(), &'static str> {
        let _operation = self.component_operation.read().map_err(|_| "component.operation_state_unavailable")?;
        let exists = self.instances.get(&binding.instance_id).map_err(|_| "inspiration.instance_unavailable")?;
        let person = &scope.native.owner_person_id;
        let workspace = &scope.native.personal_workspace_id;
        if exists.person_id != *person || exists.workspace_id != *workspace || exists.component_id != crate::inspiration_owner::COMPONENT_ID {
            return Err("inspiration.instance_unavailable");
        }
        self.bindings.release_secondary(&ComponentViewReleaseRequest { binding_id: binding.binding_id.clone(), expected_binding_revision: binding.revision },
            &TrustedComponentViewContext { person_id: person.clone(), workspace_id: workspace.clone(), desktop_session_id: "desktop-personal".to_owned() })
            .map(|_| ()).map_err(|error| map_view_binding_error(error.kind()))
    }

    pub(crate) fn with_inspiration_instance<T>(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        instance_id: &str,
        for_new_work: bool,
        operation: impl FnOnce(&ComponentInstanceMetadataStore, &ComponentInstanceRecord) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _operation = self.component_operation.read().map_err(|_| "component.operation_state_unavailable")?;
        self.with_inspiration_instance_locked(scope, instance_id, for_new_work, operation)
    }

    // Caller already holds the ordinary component Task submission read gate.
    pub(crate) fn with_inspiration_instance_locked<T>(
        &self,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        instance_id: &str,
        for_new_work: bool,
        operation: impl FnOnce(&ComponentInstanceMetadataStore, &ComponentInstanceRecord) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let person = &scope.native.owner_person_id;
        let workspace = &scope.native.personal_workspace_id;
        self.ensure_person_loaded(person, workspace)?;
        let instance = self.instances.get_available(instance_id).map_err(|_| "inspiration.instance_unavailable")?;
        if instance.person_id != *person || instance.workspace_id != *workspace
            || instance.component_id != crate::inspiration_owner::COMPONENT_ID
            || !matches!(instance.state, ComponentInstanceState::Active | ComponentInstanceState::Suspended)
        {
            return Err("inspiration.instance_unavailable");
        }
        let author = self.authors.manifest(&instance.component_id).ok_or("inspiration.instance_unavailable")?;
        if author.trust_level != yichen_contracts::ComponentTrustLevel::System
            || author.provider_id != "provider.yichen"
            || self.sources.instance_binding(&instance)?.is_some()
        {
            return Err("inspiration.instance_unavailable");
        }
        if for_new_work {
            if instance.state != ComponentInstanceState::Active {
                return Err("inspiration.instance_unavailable");
            }
            if author.component_version != instance.component_version {
                return Err("inspiration.instance_version_retired");
            }
            self.inspiration_activation(person)?;
        }
        operation(self.metadata.as_ref().ok_or("inspiration.owner_unavailable")?, &instance)
    }

    pub(crate) fn bind_runtime_source(
        &self,
        identity: &crate::auth::DesktopIdentityState,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        owner: yichen_mod_store::RuntimeOwnerIdentity,
        store: Arc<yichen_mod_store::PostgresModStore>,
        host_session_ref: String,
        gate: Arc<
            dyn crate::component_package_install::ComponentRuntimeActivationPort + Send + Sync,
        >,
    ) -> Result<(), &'static str> {
        let _operation = self
            .component_operation
            .write()
            .map_err(|_| "component.operation_state_unavailable")?;
        // Match logout's component lock order. A late warmup cannot publish a
        // source after the original identity has been revoked and cleared.
        identity.check_interconnect_scope(scope)?;
        if owner.person_id != scope.native.owner_person_id
            || owner.workspace_id != scope.native.personal_workspace_id
        {
            return Err("component.runtime_source_scope_mismatch");
        }
        self.sources
            .bind_workspace(owner, store, host_session_ref, gate)
    }

    fn source_snapshot_for_scope(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Option<Arc<ComponentSourceSnapshot>>, &'static str> {
        let base = self.sources.snapshot(person_id, workspace_id, &self.authors, &self.registry)?;
        let Some(storage) = &self.metadata else { return Ok(base); };
        let mut cache = self.blank_projection.lock().map_err(|_| "component.blank_unavailable")?;
        let upstream = base.as_ref().map(|b| b.catalog().catalog.clone());
        if let Some((person,workspace,binding,projected)) = cache.as_ref()
            && person == person_id && workspace == workspace_id && binding == &upstream {
            return Ok(projected.clone());
        }
        let records = match crate::component_blank::Declarations::read(storage,person_id,workspace_id) {
            Ok(records) => records,
            // Blank metadata is not evidence about the availability of other
            // components. Leave corrupt records in place; do not publish over them.
            Err(_) => return Ok(base),
        };
        let owner = yichen_mod_store::RuntimeOwnerIdentity {person_id:person_id.into(), workspace_id:workspace_id.into()};
        let result = ComponentSourceSnapshot::with_blank_declarations(base.as_ref(),owner,&self.authors,&self.registry,&records)?;
        *cache = Some((person_id.into(),workspace_id.into(),upstream,result.clone()));
        Ok(result)
    }

    pub(crate) fn create_blank<G>(&self,person:&str,workspace:&str,request:&str,name:&str,
        data:&crate::component_user_data::DesktopComponentUserDataState, admit:impl FnOnce()->Result<G,&'static str>,
    ) -> Result<crate::component_blank::BlankReceipt,&'static str> {
        let _operation = self.component_operation.write().map_err(|_| "component.operation_state_unavailable")?;
        let store = self.metadata.as_ref().ok_or("component.blank_unavailable")?;
        let base = self.sources.snapshot(person,workspace,&self.authors,&self.registry)?;
        let mut cache = self.blank_projection.lock().map_err(|_| "component.blank_unavailable")?;
        let mut records = crate::component_blank::Declarations::read(store,person,workspace)?;
        let _commit = admit()?;
        *cache = None;
        records.create(store,data,person,workspace,request,name,|candidate,id| {
            if base.as_ref().is_some_and(|s| s.authors.manifest(id).is_some() || s.unavailable().contains_key(id)) {
                return Err("component.blank_registration_conflict");
            }
            let owner = yichen_mod_store::RuntimeOwnerIdentity { person_id:person.into(),workspace_id:workspace.into() };
            let projected = ComponentSourceSnapshot::with_blank_declarations(base.as_ref(),owner,&self.authors,&self.registry,candidate)?
                .ok_or("component.blank_registration_conflict")?;
            projected.authors.manifest(id).ok_or("component.blank_registration_conflict").map(|_| ())
        })
    }

    pub(crate) fn blank_info(&self,person:&str,workspace:&str,id:&str,binding_id:&str,revision:u64,
        data:&crate::component_user_data::DesktopComponentUserDataState) -> Result<crate::component_blank::BlankReceipt,&'static str> {
        let _operation = self.component_operation.read().map_err(|_| "component.operation_state_unavailable")?;
        self.commands.activation().require_enabled(person,id)?;
        let binding = self.bindings.list_active("desktop-personal").map_err(|_| "component.view_unavailable")?.into_iter()
            .find(|b| b.binding_id == binding_id && b.component_id == id && b.revision == revision &&
                b.trust_level == yichen_contracts::ComponentTrustLevel::Declarative &&
                matches!(&b.render_target, yichen_contracts::ComponentRenderTarget::Declarative { schema_id } if schema_id == crate::component_blank::SCHEMA))
            .ok_or("component.view_binding_not_found")?;
        let instance = self.instances.get_available(&binding.instance_id).map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person || instance.workspace_id != workspace || instance.component_id != id ||
            instance.component_version != binding.component_version || self.sources.instance_binding(&instance)?.is_some() {
            return Err("component.instance_context_mismatch");
        }
        let records = crate::component_blank::Declarations::read(self.metadata.as_ref().ok_or("component.blank_unavailable")?,person,workspace)?;
        Ok(crate::component_blank::BlankReceipt {component_id:id.into(),name:records.name(id).ok_or("component.blank_unavailable")?.clone(),
            data_path:data.blank_data_path(person,id,false)?})
    }

    fn author_for_instance(
        &self,
        instance: &ComponentInstanceRecord,
    ) -> Result<Option<ComponentAuthorManifest>, &'static str> {
        if let Some(source) = self.sources.instance_binding(instance)? {
            return Ok(Some(source.version().author().clone()));
        }
        if crate::component_blank::reserved(&instance.component_id) {
            return Ok(self.source_snapshot_for_scope(&instance.person_id,&instance.workspace_id)?
                .and_then(|s| s.authors.manifest(&instance.component_id).filter(|a| a.component_version == instance.component_version).cloned()));
        }
        Ok(self
            .authors
            .manifest(&instance.component_id)
            .filter(|author| author.component_version == instance.component_version)
            .cloned())
    }

    /// The trusted local surface resolves this from its actual native view
    /// binding/instance. Child claims are never an alternate lookup identity.
    pub(crate) fn capture_instance_source(
        &self,
        person_id: &str,
        workspace_id: &str,
        instance_id: &str,
    ) -> Result<Option<Arc<ComponentInstanceSourceBinding>>, &'static str> {
        let _operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let instance = self
            .instances
            .get_available(instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err("component.instance_context_mismatch");
        }
        let source = self.sources.instance_binding(&instance)?;
        if source.is_none() && self.author_for_instance(&instance)?.is_none() {
            return Err("component.source_unavailable");
        }
        Ok(source)
    }

    pub(crate) fn capture_local_runtime_view(
        &self,
        person_id: &str,
        workspace_id: &str,
        binding_id: &str,
        revision: u64,
    ) -> Result<(ComponentViewBinding, Arc<ComponentInstanceSourceBinding>), &'static str> {
        let _operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let binding = self
            .bindings
            .list_active("desktop-personal")
            .map_err(|_| "component.view_unavailable")?
            .into_iter()
            .find(|binding| binding.binding_id == binding_id)
            .ok_or("component.view_binding_not_found")?;
        if binding.revision != revision
            || binding.trust_level != yichen_contracts::ComponentTrustLevel::TrustedLocal
            || !matches!(
                binding.render_target,
                yichen_contracts::ComponentRenderTarget::TrustedLocalBundle { .. }
            )
        {
            return Err("component.local_bundle.binding_invalid");
        }
        let instance = self
            .instances
            .get_available(&binding.instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id
            || instance.workspace_id != workspace_id
            || instance.component_id != binding.component_id
            || instance.component_version != binding.component_version
        {
            return Err("component.instance_context_mismatch");
        }
        let source = self
            .sources
            .instance_binding(&instance)?
            .ok_or("component.source_unavailable")?;
        Ok((binding, source))
    }

    pub(crate) fn installed_private_worker_profile(
        &self,
        person_id: &str,
        workspace_id: &str,
        instance_id: &str,
        module_ref: &str,
        bindings: &[crate::private_tool_host::PrivateToolBinding],
    ) -> Result<
        Option<crate::private_tool_worker_assets::TrustedPrivateToolWorkerModule>,
        &'static str,
    > {
        let Some(source) = self.capture_instance_source(person_id, workspace_id, instance_id)?
        else {
            return Ok(None);
        };
        source.require_new_admission()?;
        source
            .version()
            .worker_assets()
            .ok_or("component.private_worker_unavailable")?
            .module_profile(&source.pin().component_id, module_ref, bindings)
            .map(Some)
    }

    pub(crate) fn runtime_source_unavailable(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<BTreeMap<String, &'static str>, &'static str> {
        Ok(self
            .source_snapshot_for_scope(person_id, workspace_id)?
            .map_or_else(BTreeMap::new, |source| source.unavailable().clone()))
    }

    pub(crate) fn invalidate_runtime_source(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<(), &'static str> {
        self.sources.invalidate_workspace(person_id, workspace_id)
    }

    /// Called only after the original repository head stopped new admission.
    /// A pending return is not cancellation or evidence of completed I/O.
    pub(crate) fn drain_stopped_runtime_component(
        &self,
        person_id: &str,
        workspace_id: &str,
        component_id: &str,
    ) -> Result<(Vec<String>, usize), &'static str> {
        let instances =
            self.sources
                .stopped_component_instances(person_id, workspace_id, component_id)?;
        self.drain_runtime_instances(person_id, workspace_id, component_id, instances)
    }

    fn drain_runtime_instances(
        &self,
        person_id: &str,
        workspace_id: &str,
        component_id: &str,
        instances: Vec<String>,
    ) -> Result<(Vec<String>, usize), &'static str> {
        let mut retired = Vec::new();
        let mut waiting = 0;
        for instance_id in instances {
            let current = self
                .instances
                .get_available(&instance_id)
                .map_err(|_| "component.instance_unavailable")?;
            if current.person_id != person_id
                || current.workspace_id != workspace_id
                || current.component_id != component_id
            {
                return Err("component.instance_context_mismatch");
            }
            if current.state == ComponentInstanceState::Destroyed {
                let source_result = {
                    let _operation = self
                        .component_operation
                        .write()
                        .map_err(|_| "component.operation_state_unavailable")?;
                    self.sources.finalize_instance(&current, false)
                };
                self.complete_instance_retirement(&current, source_result)?;
                retired.push(instance_id);
                continue;
            }
            let trace = yichen_contracts::TraceContext::root(random_hex(16)?, random_hex(8)?)
                .map_err(|_| "desktop.trace_unavailable")?;
            let request = CommandEnvelope::new(
                trace,
                format!("runtime-drain-{}", random_hex(16)?),
                COMPONENT_INSTANCE_CONTROL_COMMAND,
                ComponentInstanceControlRequest {
                    instance_id: instance_id.clone(),
                    expected_revision: current.revision,
                    action: ComponentInstanceControlAction::Destroy,
                },
            )
            .map_err(|_| "desktop.invalid_command_envelope")?;
            match self.handle_instance_control(
                request,
                Some((person_id.to_owned(), workspace_id.to_owned())),
            ) {
                Ok(_) => retired.push(instance_id),
                Err("component.instance_work_draining") => waiting += 1,
                Err(error) => return Err(error),
            }
        }
        Ok((retired, waiting))
    }

    pub(crate) fn agent_observation_records(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Vec<ComponentInstancePersistenceRecord>, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.ensure_person_loaded(person_id, workspace_id)?;
        self.instances
            .observable_records_for_person(person_id)
            .map_err(|_| "component.instance_list_failed")
            .map(|records| {
                records
                    .into_iter()
                    .filter(|entry| entry.record.workspace_id == workspace_id)
                    .collect()
            })
    }

    #[must_use]
    pub fn diagnostic_component_for_instance(
        &self,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Option<String> {
        self.instances.get(instance_id).ok().and_then(|instance| {
            (instance.person_id == person_id && instance.workspace_id == workspace_id)
                .then_some(instance.component_id)
        })
    }

    #[must_use]
    pub fn diagnostic_context_for_binding(
        &self,
        binding_id: &str,
        person_id: &str,
        workspace_id: &str,
    ) -> Option<(String, String)> {
        let (component_id, instance_id) =
            self.bindings.diagnostic_owner(binding_id).ok().flatten()?;
        let instance = self.instances.get(&instance_id).ok()?;
        (instance.component_id == component_id
            && instance.person_id == person_id
            && instance.workspace_id == workspace_id)
            .then_some((component_id, instance_id))
    }

    #[cfg(test)]
    pub fn authorize_standard_tool_scope(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        package_id: &str,
        required_feature_slices: &[&str],
    ) -> Result<(), &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.authorize_standard_tool_scope_locked(
            component_id,
            instance_id,
            person_id,
            package_id,
            required_feature_slices,
        )
    }

    pub fn with_authorized_standard_tool_scope<T>(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        package_id: &str,
        required_feature_slices: &[&str],
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.authorize_standard_tool_scope_locked(
            component_id,
            instance_id,
            person_id,
            package_id,
            required_feature_slices,
        )?;
        operation()
    }

    #[cfg(windows)]
    pub(crate) fn try_with_authorized_standard_tool_scope<T>(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        package_id: &str,
        required_feature_slices: &[&str],
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _component_operation = self.try_hold_standard_tool_scope(
            component_id, instance_id, person_id, package_id, required_feature_slices,
        )?;
        operation()
    }

    /// Admit the final local file operation before the original is locked.
    /// The caller may keep this only across the bounded native transaction.
    #[cfg(windows)]
    pub(crate) fn try_hold_standard_tool_scope(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        package_id: &str,
        required_feature_slices: &[&str],
    ) -> Result<std::sync::RwLockReadGuard<'_, ()>, &'static str> {
        let _component_operation = self.component_operation.try_read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.authorize_standard_tool_scope_locked(
            component_id, instance_id, person_id, package_id, required_feature_slices,
        )?;
        Ok(_component_operation)
    }

    pub(crate) fn with_authorized_standard_task_scope<T>(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        native_principal_id: &str,
        workspace_id: &str,
        task_type_id: Option<&str>,
        operation: impl FnOnce(
            Option<yichen_contracts::StandardTaskProducerBinding>,
        ) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.with_standard_task_scope(
            component_id, instance_id, person_id, native_principal_id, workspace_id,
            task_type_id, true, operation,
        )
    }

    pub(crate) fn with_authorized_standard_task_receipt<T>(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        native_principal_id: &str,
        workspace_id: &str,
        task_type_id: Option<&str>,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.with_standard_task_scope(
            component_id, instance_id, person_id, native_principal_id, workspace_id,
            task_type_id, false, |_| operation(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_standard_task_scope<T>(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        native_principal_id: &str,
        workspace_id: &str,
        task_type_id: Option<&str>,
        submit: bool,
        operation: impl FnOnce(
            Option<yichen_contracts::StandardTaskProducerBinding>,
        ) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.authorize_standard_tool_scope_locked(
            component_id,
            instance_id,
            person_id,
            yichen_standard_tools::LLM_WORKBENCH_PACKAGE_ID,
            &["llm.task.submit"],
        )?;
        let instance = self
            .instances
            .get_available(instance_id)
            .map_err(|_| "component.standard_tool_scope_denied")?;
        if instance.workspace_id != workspace_id {
            return Err("component.standard_tool_scope_denied");
        }
        if submit {
            self.commands.activation().require_enabled(person_id, component_id)?;
        }
        let manifest = self
            .author_for_instance(&instance)?
            .ok_or("component.standard_tool_scope_denied")?;
        if standard_task_declaration(&manifest, task_type_id)?.is_none() {
            return operation(None);
        }
        let catalog = if let Some(source) = self.sources.instance_binding(&instance)? {
            source.catalog_binding().clone()
        } else {
            self.catalog_snapshot()?.catalog
        };
        let binding = standard_task_binding_for_author(
            &manifest,
            &catalog,
            native_principal_id,
            workspace_id,
            &instance,
            task_type_id,
        )?;
        operation(binding)
    }

    pub(crate) fn capture_standard_tool_scope_for_loan(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        workspace_id: &str,
        package_id: &str,
        required_feature_slices: &[&str],
    ) -> Result<ComponentToolLoanScope, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        if required_feature_slices.is_empty() {
            return Err("component.private_tool_scope_denied");
        }
        self.authorize_standard_tool_scope_locked(
            component_id,
            instance_id,
            person_id,
            package_id,
            required_feature_slices,
        )?;
        let instance = self
            .instances
            .get_available(instance_id)
            .map_err(|_| "component.private_tool_scope_denied")?;
        if instance.workspace_id != workspace_id {
            return Err("component.private_tool_scope_denied");
        }
        let package_id = canonical_standard_tool_package_id(package_id);
        let submit_activation_generation = if package_id == yichen_standard_tools::LLM_WORKBENCH_PACKAGE_ID
            && required_feature_slices.contains(&"llm.task.submit")
        {
            Some(self.commands.activation().require_enabled(person_id, component_id)?)
        } else {
            None
        };
        Ok(ComponentToolLoanScope {
            owner: Arc::clone(&self.private_tool_scope_owner),
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            component_id: component_id.to_owned(),
            component_version: instance.component_version.clone(),
            instance_id: instance_id.to_owned(),
            package_id: package_id.to_owned(),
            required_feature_slices: required_feature_slices
                .iter()
                .map(|feature| (*feature).to_owned())
                .collect(),
            submit_activation_generation,
            source: self.sources.instance_binding(&instance)?,
        })
    }

    /// The ordinary tool entry still requires Active. Only a previously
    /// captured task capability survives visual suspension; destruction and
    /// other unavailable states continue to fence new operations.
    pub(crate) fn with_borrowed_standard_tool_scope<T>(
        &self,
        scope: &ComponentToolLoanScope,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.with_borrowed_standard_tool_scope_locked(scope, operation)
    }

    pub(crate) fn with_borrowed_task_submit_scope<T>(
        &self,
        scope: &ComponentToolLoanScope,
        mark_dispatch: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _component_operation = self.component_operation.read()
            .map_err(|_| "component.operation_state_unavailable")?;
        self.with_borrowed_standard_tool_scope_locked(scope, || {
            let current = self.commands.activation().require_enabled(&scope.person_id, &scope.component_id)?;
            if scope.submit_activation_generation != Some(current) {
                return Err("component.activation_generation_changed");
            }
            mark_dispatch()
        })
    }

    fn with_borrowed_standard_tool_scope_locked<T>(
        &self,
        scope: &ComponentToolLoanScope,
        operation: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        if !Arc::ptr_eq(&self.private_tool_scope_owner, &scope.owner) {
            return Err("component.private_tool_scope_denied");
        }
        let instance = self
            .instances
            .get_available(&scope.instance_id)
            .map_err(|_| "component.private_tool_scope_denied")?;
        if instance.person_id != scope.person_id
            || instance.workspace_id != scope.workspace_id
            || instance.component_id != scope.component_id
            || instance.component_version != scope.component_version
            || !matches!(
                instance.state,
                ComponentInstanceState::Active | ComponentInstanceState::Suspended
            )
        {
            return Err("component.private_tool_scope_denied");
        }
        if let Some(source) = &scope.source {
            if !source.matches_instance(&instance)
                || !self
                    .sources
                    .instance_binding(&instance)?
                    .is_some_and(|current| Arc::ptr_eq(&current, source))
                || !source.permits(
                    &scope.package_id,
                    &scope
                        .required_feature_slices
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                )
            {
                return Err("component.private_tool_scope_denied");
            }
            return operation();
        }
        let authorized = self
            .authors
            .manifest(&scope.component_id)
            .filter(|manifest| manifest.component_version == scope.component_version)
            .and_then(|manifest| {
                manifest
                    .content
                    .tool_requirements
                    .iter()
                    .find(|requirement| {
                        canonical_standard_tool_package_id(&requirement.package_id)
                            == scope.package_id
                    })
            })
            .is_some_and(|requirement| {
                scope.required_feature_slices.iter().all(|required| {
                    requirement
                        .declared_feature_slices()
                        .any(|available| available == required.as_str())
                })
            });
        if !authorized {
            return Err("component.private_tool_scope_denied");
        }
        operation()
    }

    pub(crate) fn standard_task_provider_registrations(
        &self,
    ) -> Result<Vec<yichen_jobs::StandardTaskProviderRegistration>, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let catalog = self.catalog_snapshot()?;
        Ok(catalog
            .components
            .into_iter()
            .filter(|component| component.enabled)
            .filter_map(|component| {
                self.authors
                    .manifest(&component.component_id)
                    .filter(|manifest| !manifest.task_types.is_empty())
                    .map(|manifest| yichen_jobs::StandardTaskProviderRegistration {
                        provider_id: component.component_id.clone(),
                        display_name: component.display_name.clone(),
                        task_types: manifest.task_types.clone(),
                    })
            })
            .collect())
    }

    pub(crate) fn standard_task_provider_registrations_for_scope(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Vec<yichen_jobs::StandardTaskProviderRegistration>, &'static str> {
        let _operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let source = self.source_snapshot_for_scope(person_id, workspace_id)?;
        let catalog = source.as_ref().map_or_else(
            || self.catalog_snapshot(),
            |source| Ok(source.catalog().clone()),
        )?;
        let authors = source
            .as_ref()
            .map_or(&self.authors, |source| &source.authors);
        Ok(catalog
            .components
            .iter()
            .filter(|component| component.enabled)
            .filter_map(|component| {
                authors
                    .manifest(&component.component_id)
                    .filter(|manifest| !manifest.task_types.is_empty())
                    .map(|manifest| yichen_jobs::StandardTaskProviderRegistration {
                        provider_id: component.component_id.clone(),
                        display_name: component.display_name.clone(),
                        task_types: manifest.task_types.clone(),
                    })
            })
            .collect())
    }

    fn authorize_standard_tool_scope_locked(
        &self,
        component_id: &str,
        instance_id: &str,
        person_id: &str,
        package_id: &str,
        required_feature_slices: &[&str],
    ) -> Result<(), &'static str> {
        let instance = self
            .instances
            .get_available(instance_id)
            .map_err(|_| "component.standard_tool_scope_denied")?;
        if instance.person_id != person_id
            || instance.component_id != component_id
            || instance.state != ComponentInstanceState::Active
        {
            return Err("component.standard_tool_scope_denied");
        }
        if let Some(source) = self.sources.instance_binding(&instance)? {
            source.require_new_admission()?;
            return if source.permits(package_id, required_feature_slices) {
                Ok(())
            } else {
                Err("component.standard_tool_scope_denied")
            };
        }
        let manifest = self
            .authors
            .manifest(component_id)
            .filter(|manifest| manifest.component_version == instance.component_version)
            .ok_or("component.standard_tool_scope_denied")?;
        let canonical_package_id = canonical_standard_tool_package_id(package_id);
        let authorized = manifest
            .content
            .tool_requirements
            .iter()
            .find(|requirement| {
                canonical_standard_tool_package_id(&requirement.package_id) == canonical_package_id
            })
            .is_some_and(|requirement| {
                required_feature_slices.iter().all(|required| {
                    requirement
                        .declared_feature_slices()
                        .any(|available| available == *required)
                })
            });
        if !authorized {
            return Err("component.standard_tool_scope_denied");
        }
        Ok(())
    }

    pub fn clear_person(&self, person_id: &str) -> Result<(), &'static str> {
        let _component_operation = self
            .component_operation
            .write()
            .map_err(|_| "component.operation_state_unavailable")?;
        let _metadata_operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        let mut first_failure = None;
        let mut instance_ids = self
            .instances
            .persistence_records_for_person(person_id)
            .map(|records| {
                records
                    .into_iter()
                    .map(|record| record.record.instance_id)
                    .collect::<std::collections::BTreeSet<_>>()
            })
            .unwrap_or_else(|_| {
                first_failure = Some("component.instance_metadata_clear_failed");
                std::collections::BTreeSet::new()
            });
        match self.runtime.list(&InstanceListRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            person_id: person_id.to_owned(),
            workspace_id: None,
            owner: None,
            include_destroyed: true,
        }) {
            Ok(entries) => {
                instance_ids.extend(entries.into_iter().map(|entry| entry.instance.instance_id))
            }
            Err(_) => {
                first_failure.get_or_insert("component.instance_runtime_clear_failed");
            }
        }
        let instance_ids = instance_ids.into_iter().collect::<Vec<_>>();

        // Revoke producers and projections first. Logout teardown never rolls
        // old identity facts back into memory, even when a later layer fails.
        if let Err(error) = self.commands.clear_person(person_id) {
            first_failure.get_or_insert(error);
            let _ = self.commands.clear_person(person_id);
        }
        if self.bindings.purge_instances(&instance_ids).is_err() {
            first_failure.get_or_insert("component.view_binding_clear_failed");
        }
        if let Err(error) = self.content.clear_person(person_id) {
            first_failure.get_or_insert(error);
            let _ = self.content.clear_person(person_id);
        }
        if self.runtime.remove_person(person_id).is_err() {
            first_failure.get_or_insert("component.instance_runtime_clear_failed");
        }
        if self.instances.remove_person(person_id).is_err() {
            first_failure.get_or_insert("component.instance_metadata_clear_failed");
        }
        match self.loaded_scopes.lock() {
            Ok(mut loaded) => {
                loaded.remove(person_id);
            }
            Err(_) => {
                first_failure.get_or_insert("component.metadata_state_unavailable");
            }
        }
        match self.dormant_records.lock() {
            Ok(mut dormant) => {
                dormant.remove(person_id);
            }
            Err(_) => {
                first_failure.get_or_insert("component.metadata_state_unavailable");
            }
        }
        match self.deferred_metadata_sources.lock() {
            Ok(mut deferred) => {
                deferred.remove(person_id);
            }
            Err(_) => {
                first_failure.get_or_insert("component.metadata_state_unavailable");
            }
        }
        if let Err(error) = self.sources.revoke_person(person_id) {
            first_failure.get_or_insert(error);
        }
        first_failure.map_or(Ok(()), Err)
    }

    fn ensure_person_loaded(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<(), &'static str> {
        let Some(metadata) = &self.metadata else {
            return Ok(());
        };
        let _operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        if let Some(loaded_workspace) = self
            .loaded_scopes
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .cloned()
        {
            return if loaded_workspace == workspace_id {
                Ok(())
            } else {
                Err("component.workspace_context_switch_unsupported")
            };
        }
        let source_result = self.source_snapshot_for_scope(person_id, workspace_id);
        let source = match &source_result {
            Ok(source) => source.clone(),
            Err(error) if metadata_source_error_is_unavailable(error) => None,
            Err(error) => return Err(*error),
        };
        let registry = source
            .as_ref()
            .map_or(&self.registry, |source| &source.registry);
        let manager_before = self
            .instances
            .snapshot_person(person_id)
            .map_err(|_| "component.metadata_snapshot_unavailable")?;
        let runtime_before = self
            .runtime
            .list(&InstanceListRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                person_id: person_id.to_owned(),
                workspace_id: None,
                owner: None,
                include_destroyed: true,
            })
            .map_err(|_| "component.instance_runtime_restore_failed")?;
        let command_instance_ids = self
            .instances
            .list()
            .map_err(|_| "component.metadata_snapshot_unavailable")?
            .into_iter()
            .filter(|record| record.person_id == person_id)
            .map(|record| record.instance_id)
            .chain(
                runtime_before
                    .iter()
                    .map(|entry| entry.instance.instance_id.clone()),
            )
            .collect::<std::collections::BTreeSet<_>>();
        let command_before = command_instance_ids
            .into_iter()
            .map(|instance_id| {
                self.commands
                    .snapshot_instance_for_rollback(&instance_id)
                    .map(|snapshot| (instance_id, snapshot))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let dormant_before = self
            .dormant_records
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .cloned();
        let deferred_before = self
            .deferred_metadata_sources
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .cloned();
        let loaded = metadata.load(person_id)?;
        if let Some(issue) = loaded.issue {
            self.record_diagnostic_with_cause(
                YichenDiagnosticCode::ComponentMetadataReadFailed,
                None,
                issue.cause_code(),
            );
        }
        let had_invalid_candidate = loaded.had_invalid_candidate;
        let write_protected = loaded.write_protected;
        let normalized = self.normalize_persistable_records_with_sources(
            person_id,
            loaded.records,
            &deferred_before.clone().unwrap_or_default(),
            |person, workspace| {
                if workspace == workspace_id {
                    source_result.clone()
                } else {
                    self.source_snapshot_for_scope(person, workspace)
                }
            },
        )?;
        let policy_rejected = !normalized.rejected.is_empty();
        for rejected in &normalized.rejected {
            self.record_diagnostic_context(
                YichenDiagnosticCode::ComponentMetadataRecordRejected,
                Some(&rejected.component_id),
                Some(&rejected.instance_id),
                Some(rejected.cause_code),
            );
        }
        for persisted in &normalized.deferred {
            if let Some(reason) = normalized.deferrals.get(&persisted.record.instance_id) {
                self.record_diagnostic_context(
                    YichenDiagnosticCode::ComponentInitializationFailed,
                    Some(&persisted.record.component_id),
                    Some(&persisted.record.instance_id),
                    Some(reason.cause_code()),
                );
            }
        }
        let (active_records, mut dormant_records): (Vec<_>, Vec<_>) = normalized
            .records
            .into_iter()
            .partition(|persisted| persisted.record.workspace_id == workspace_id);
        let release_versions = active_records
            .iter()
            .map(|persisted| {
                (
                    persisted.record.instance_id.clone(),
                    persisted.record.component_version.clone(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        dormant_records.extend(normalized.deferred);
        let report = self
            .instances
            .restore_person(
                registry,
                active_records,
                &TrustedComponentInstanceContext {
                    person_id: person_id.to_owned(),
                    workspace_id: workspace_id.to_owned(),
                    desktop_session_id: "desktop-personal".to_owned(),
                    created_at_unix_ms: unix_time_ms()?,
                },
                &self.dependencies,
            )
            .map_err(|_| "component.metadata_restore_failed")?;
        self.dormant_records
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .insert(person_id.to_owned(), dormant_records);
        self.deferred_metadata_sources
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .insert(person_id.to_owned(), normalized.deferrals);
        for rejected in &report.rejected {
            self.record_diagnostic_context(
                YichenDiagnosticCode::ComponentMetadataRecordRejected,
                rejected.component_id.as_deref(),
                rejected.instance_id.as_deref(),
                Some(metadata_rejection_cause(rejected.reason)),
            );
        }
        let mut completed_runtime_restores = 0;
        let mut restored_source_instances = Vec::new();
        let reconstruction = (|| -> Result<(), &'static str> {
            for instance in &report.restored {
                if instance.state == yichen_contracts::ComponentInstanceState::BlockedDependency {
                    continue;
                }
                #[cfg(test)]
                if self.fail_component_restore_for_test(completed_runtime_restores)? {
                    return Err("component.instance_runtime_restore_failed");
                }
                if let Some(source) = &source
                    && self
                        .sources
                        .bind_created_instance(source, instance)?
                        .is_some()
                {
                    restored_source_instances.push(instance.clone());
                }
                let created = self
                    .runtime
                    .create_or_reuse(&InstanceCreateRequest {
                        contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                        owner_kind: InstanceOwnerKind::Component,
                        owner_id: instance.component_id.clone(),
                        instance_id: instance.instance_id.clone(),
                        person_id: instance.person_id.clone(),
                        workspace_id: instance.workspace_id.clone(),
                    })
                    .map_err(|_| "component.instance_runtime_restore_failed")?;
                if instance.state == yichen_contracts::ComponentInstanceState::Suspended {
                    self.runtime
                        .suspend(&InstanceRevisionRequest {
                            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                            instance_id: instance.instance_id.clone(),
                            person_id: instance.person_id.clone(),
                            workspace_id: instance.workspace_id.clone(),
                            expected_revision: created.entry.instance.revision,
                        })
                        .map_err(|_| "component.instance_runtime_restore_failed")?;
                }
                self.commands
                    .allow_instance(&instance.instance_id, &instance.person_id)?;
                completed_runtime_restores += 1;
            }
            Ok(())
        })();
        if let Err(error) = reconstruction {
            self.rollback_person_load(
                person_id,
                workspace_id,
                manager_before,
                runtime_before,
                command_before,
                dormant_before,
                deferred_before,
            )?;
            for instance in restored_source_instances {
                self.sources.finalize_instance(&instance, true)?;
            }
            return Err(error);
        }
        let release_version_changed = report.restored.iter().any(|record| {
            release_versions.get(&record.instance_id) != Some(&record.component_version)
        });
        if !write_protected
            && (had_invalid_candidate
                || policy_rejected
                || !report.rejected.is_empty()
                || release_version_changed)
            && self.persist_person(person_id).is_err()
        {
            self.record_diagnostic_with_cause(
                YichenDiagnosticCode::ComponentMetadataReadFailed,
                None,
                "component.metadata_write_failed",
            );
        }
        self.loaded_scopes
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .insert(person_id.to_owned(), workspace_id.to_owned());
        Ok(())
    }

    fn rollback_person_load(
        &self,
        person_id: &str,
        _workspace_id: &str,
        manager_before: ComponentInstancePersonSnapshot,
        runtime_before: Vec<InstanceRuntimeEntry>,
        command_before: Vec<(String, crate::component_commands::ComponentCommandRollback)>,
        dormant_before: Option<Vec<ComponentInstancePersistenceRecord>>,
        deferred_before: Option<BTreeMap<String, MetadataSourceDeferral>>,
    ) -> Result<(), &'static str> {
        self.commands
            .clear_person(person_id)
            .map_err(|_| "component.metadata_rollback_failed")?;
        for (instance_id, snapshot) in command_before {
            self.commands
                .allow_instance(&instance_id, person_id)
                .map_err(|_| "component.metadata_rollback_failed")?;
            self.commands
                .restore_instance_for_rollback(&instance_id, snapshot)
                .map_err(|_| "component.metadata_rollback_failed")?;
        }
        self.runtime
            .remove_person(person_id)
            .map_err(|_| "component.metadata_rollback_failed")?;
        for entry in runtime_before {
            self.runtime
                .restore_entry_for_rollback(entry)
                .map_err(|_| "component.metadata_rollback_failed")?;
        }
        self.restore_transaction_snapshot(person_id, manager_before)?;
        let mut dormant = self
            .dormant_records
            .lock()
            .map_err(|_| "component.metadata_rollback_failed")?;
        match dormant_before {
            Some(records) => {
                dormant.insert(person_id.to_owned(), records);
            }
            None => {
                dormant.remove(person_id);
            }
        }
        drop(dormant);
        let mut deferred = self
            .deferred_metadata_sources
            .lock()
            .map_err(|_| "component.metadata_rollback_failed")?;
        match deferred_before {
            Some(reasons) => {
                deferred.insert(person_id.to_owned(), reasons);
            }
            None => {
                deferred.remove(person_id);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn fail_component_restore_for_test(
        &self,
        completed_runtime_restores: usize,
    ) -> Result<bool, &'static str> {
        let mut fail_after = self
            .restore_fail_after
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        if fail_after.is_some_and(|limit| completed_runtime_restores >= limit) {
            *fail_after = None;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[cfg(test)]
    fn fail_restore_after_for_test(&self, completed_runtime_restores: usize) {
        *self.restore_fail_after.lock().expect("restore failpoint") =
            Some(completed_runtime_restores);
    }

    fn persist_person(&self, person_id: &str) -> Result<(), &'static str> {
        let Some(metadata) = &self.metadata else {
            return Ok(());
        };
        let mut records = self
            .instances
            .persistence_records_for_person(person_id)
            .map_err(|_| "component.metadata_snapshot_unavailable")?;
        records.extend(
            self.dormant_records
                .lock()
                .map_err(|_| "component.metadata_state_unavailable")?
                .get(person_id)
                .cloned()
                .unwrap_or_default(),
        );
        let mut ids = std::collections::BTreeSet::new();
        if records
            .iter()
            .any(|record| !ids.insert(record.record.instance_id.clone()))
        {
            return Err("component.metadata_record_invalid");
        }
        let preserved_deferrals = self
            .deferred_metadata_sources
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .cloned()
            .unwrap_or_default();
        let normalized = self.normalize_persistable_records_with_sources(
            person_id,
            records,
            &preserved_deferrals,
            |person, workspace| self.source_snapshot_for_scope(person, workspace),
        )?;
        for rejected in &normalized.rejected {
            self.record_diagnostic_context(
                YichenDiagnosticCode::ComponentMetadataRecordRejected,
                Some(&rejected.component_id),
                Some(&rejected.instance_id),
                Some(rejected.cause_code),
            );
        }
        let mut persisted = normalized.records.clone();
        persisted.extend(normalized.deferred.iter().cloned());
        persisted.sort_by(|left, right| left.record.instance_id.cmp(&right.record.instance_id));
        metadata.save(person_id, &persisted)?;
        let loaded_workspace = self
            .loaded_scopes
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .cloned();
        if let Some(workspace_id) = loaded_workspace {
            self.dormant_records
                .lock()
                .map_err(|_| "component.metadata_state_unavailable")?
                .insert(
                    person_id.to_owned(),
                    normalized
                        .records
                        .into_iter()
                        .filter(|record| record.record.workspace_id != workspace_id)
                        .chain(normalized.deferred)
                        .collect(),
                );
        }
        self.deferred_metadata_sources
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .insert(person_id.to_owned(), normalized.deferrals);
        Ok(())
    }

    fn restore_transaction_snapshot(
        &self,
        person_id: &str,
        snapshot: ComponentInstancePersonSnapshot,
    ) -> Result<(), &'static str> {
        self.instances
            .restore_person_snapshot(person_id, snapshot)
            .map_err(|_| "component.metadata_rollback_failed")
    }

    pub(crate) fn promote_transient_instance(
        &self,
        person_id: &str,
        workspace_id: &str,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<(), &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let _metadata_operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        let instance = self
            .instances
            .get(instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err("component.instance_context_mismatch");
        }
        let promoted = self
            .instances
            .promote_reserved(instance_id, reservation_owner)
            .map_err(|_| "component.instance_unavailable")?;
        if !promoted {
            return Ok(());
        }
        if self.persist_person(person_id).is_err() {
            self.instances
                .rollback_reserved_promotion(instance_id, reservation_owner)
                .map_err(|_| "component.metadata_rollback_failed")?;
            return Err("component.metadata_write_failed");
        }
        Ok(())
    }

    pub(crate) fn commit_resource_reservation<T>(
        &self,
        person_id: &str,
        workspace_id: &str,
        instance_id: &str,
        reservation_owner: &str,
        commit: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let instance = self
            .instances
            .get(instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err("component.instance_context_mismatch");
        }
        self.instances
            .commit_reserved(instance_id, reservation_owner, commit)
            .map_err(|_| "component.instance_reservation_lost")?
    }

    /// Removes a resource-created instance only while the caller still owns its
    /// reservation. This path deliberately never lazy-loads a cleared person.
    pub(crate) fn destroy_resource_reservation(
        &self,
        person_id: &str,
        workspace_id: &str,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<bool, &'static str> {
        let _component_operation = self
            .component_operation
            .write()
            .map_err(|_| "component.operation_state_unavailable")?;
        let _metadata_operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        let before = self
            .instances
            .snapshot_person(person_id)
            .map_err(|_| "component.metadata_snapshot_unavailable")?;
        let Some(current) = self.instances.get(instance_id).ok().filter(|instance| {
            instance.person_id == person_id && instance.workspace_id == workspace_id
        }) else {
            return Ok(false);
        };
        if !self
            .instances
            .is_reserved_for(instance_id, reservation_owner)
            .unwrap_or(false)
        {
            return Ok(false);
        }
        self.sources.prepare_instance_retirement(&current)?;
        let runtime_entry = self
            .runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: instance_id.to_owned(),
                person_id: person_id.to_owned(),
                workspace_id: workspace_id.to_owned(),
            })
            .map_err(|_| "component.instance_runtime_unavailable")?;
        let content_rollback = self.content.snapshot_instance_for_rollback(instance_id)?;
        let command_rollback = self.commands.snapshot_instance_for_rollback(instance_id)?;
        let destroyed = self
            .instances
            .destroy_reserved(instance_id, reservation_owner)
            .map_err(|_| "component.instance_destroy_cleanup_failed")?
            .ok_or("component.instance_reservation_lost")?;
        if self.persist_person(person_id).is_err() {
            self.restore_transaction_snapshot(person_id, before)?;
            return Err("component.metadata_write_failed");
        }
        let released = match self.bindings.reconcile_instances(&self.instances) {
            Ok(released) => released,
            Err(_) => {
                self.rollback_persisted_person(person_id, workspace_id, before)?;
                return Err("component.view_reconcile_failed");
            }
        };
        let runtime_revision = |expected_revision| InstanceRevisionRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance_id.to_owned(),
            person_id: person_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            expected_revision,
        };
        let runtime_pending = match self
            .runtime
            .mark_pending_destroy(&runtime_revision(runtime_entry.instance.revision))
        {
            Ok(pending) => pending,
            Err(_) => {
                let _ = self.bindings.restore_released_for_rollback(&released);
                self.rollback_persisted_person(person_id, workspace_id, before)?;
                return Err("component.instance_runtime_destroy_prepare_failed");
            }
        };
        if self
            .runtime
            .commit_destroy(&runtime_revision(runtime_pending.instance.revision))
            .is_err()
        {
            let _ = self
                .runtime
                .restore_entry_for_rollback(runtime_entry.clone());
            let _ = self.bindings.restore_released_for_rollback(&released);
            self.rollback_persisted_person(person_id, workspace_id, before)?;
            return Err("component.instance_runtime_destroy_failed");
        }
        if self.content.clear_instance(&destroyed.instance_id).is_err()
            || self
                .commands
                .clear_instance(&destroyed.instance_id)
                .is_err()
        {
            let _ = self
                .content
                .restore_instance_for_rollback(&destroyed.instance_id, content_rollback);
            let _ = self
                .commands
                .restore_instance_for_rollback(&destroyed.instance_id, command_rollback);
            let _ = self.runtime.restore_entry_for_rollback(runtime_entry);
            let _ = self.bindings.restore_released_for_rollback(&released);
            self.rollback_persisted_person(person_id, workspace_id, before)?;
            return Err("component.instance_destroy_cleanup_failed");
        }
        let source_result = self.sources.finalize_instance(&destroyed, false);
        drop(_metadata_operation);
        drop(_component_operation);
        self.complete_instance_retirement(&destroyed, source_result)?;
        Ok(true)
    }

    pub(crate) fn bind_instance_retirement_sink(
        &self,
        sink: Arc<InstanceRetirementSink>,
    ) -> Result<(), &'static str> {
        self.instance_retirement_sink
            .set(sink)
            .map_err(|_| "component.instance_retirement_sink_already_bound")
    }

    // A committed destruction is not undone by source settlement or native
    // view cleanup failure. Never call the native sink while holding host locks.
    fn complete_instance_retirement(
        &self,
        instance: &ComponentInstanceRecord,
        source_result: Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let native_result = self
            .instance_retirement_sink
            .get()
            .map_or(Ok(()), |sink| sink(instance));
        for error in [source_result.as_ref().err(), native_result.as_ref().err()]
            .into_iter()
            .flatten()
        {
            self.record_diagnostic_context(
                YichenDiagnosticCode::ComponentResourceDisposeFailed,
                Some(&instance.component_id),
                Some(&instance.instance_id),
                Some(error),
            );
        }
        source_result.and(native_result)
    }

    #[cfg(test)]
    pub(crate) fn is_transient_instance(&self, instance_id: &str) -> Result<bool, &'static str> {
        self.instances
            .is_transient(instance_id)
            .map_err(|_| "component.instance_unavailable")
    }

    pub(crate) fn resource_reserved_instance(
        &self,
        person_id: &str,
        workspace_id: &str,
        instance_id: &str,
        reservation_owner: &str,
    ) -> Result<ComponentInstanceRecord, &'static str> {
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let instance = self
            .instances
            .get(instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id
            || instance.workspace_id != workspace_id
            || !self
                .instances
                .is_reserved_for(instance_id, reservation_owner)
                .unwrap_or(false)
        {
            return Err("component.instance_reservation_lost");
        }
        Ok(instance)
    }

    fn rollback_persisted_person(
        &self,
        person_id: &str,
        _workspace_id: &str,
        snapshot: ComponentInstancePersonSnapshot,
    ) -> Result<(), &'static str> {
        self.restore_transaction_snapshot(person_id, snapshot)?;
        self.persist_person(person_id)
            .map_err(|_| "component.metadata_rollback_failed")
    }

    fn record_diagnostic_with_cause(
        &self,
        code: YichenDiagnosticCode,
        component_id: Option<&str>,
        cause_code: &'static str,
    ) {
        self.record_diagnostic_context(code, component_id, None, Some(cause_code));
    }

    fn record_diagnostic_context(
        &self,
        code: YichenDiagnosticCode,
        component_id: Option<&str>,
        instance_id: Option<&str>,
        cause_code: Option<&str>,
    ) {
        if let Some(diagnostics) = &self.diagnostics {
            let _ =
                diagnostics.record_with_context(code, component_id, instance_id, None, cause_code);
        }
    }

    fn normalize_persistable_records(
        &self,
        person_id: &str,
        records: Vec<ComponentInstancePersistenceRecord>,
    ) -> Result<PersistenceNormalization, &'static str> {
        self.normalize_persistable_records_with_sources(
            person_id,
            records,
            &BTreeMap::new(),
            |person, workspace| self.source_snapshot_for_scope(person, workspace),
        )
    }

    fn normalize_persistable_records_with_sources(
        &self,
        person_id: &str,
        mut records: Vec<ComponentInstancePersistenceRecord>,
        preserved_deferrals: &BTreeMap<String, MetadataSourceDeferral>,
        mut lookup_source: impl FnMut(
            &str,
            &str,
        )
            -> Result<Option<Arc<ComponentSourceSnapshot>>, &'static str>,
    ) -> Result<PersistenceNormalization, &'static str> {
        let catalog = self
            .registry
            .snapshot()
            .map_err(|_| "component.catalog_unavailable")?;
        records.sort_by(|left, right| {
            (
                left.record.created_at_unix_ms,
                left.record.instance_id.as_str(),
            )
                .cmp(&(
                    right.record.created_at_unix_ms,
                    right.record.instance_id.as_str(),
                ))
        });
        let mut accepted = Vec::new();
        let mut deferred = Vec::new();
        let mut deferrals = BTreeMap::new();
        let mut rejected = Vec::new();
        let mut seen_ids = std::collections::BTreeSet::new();
        let mut scope_counts = BTreeMap::<(String, String), usize>::new();
        let mut source_scopes =
            BTreeMap::<String, Result<Option<Arc<ComponentSourceSnapshot>>, &'static str>>::new();
        for persisted in records {
            let reject = |cause_code| PersistencePolicyRejection {
                component_id: persisted.record.component_id.clone(),
                instance_id: persisted.record.instance_id.clone(),
                cause_code,
            };
            if persisted.record.validate().is_err()
                || persisted.record.person_id != person_id
                || !matches!(
                    persisted.desired_state,
                    ComponentInstanceState::Active | ComponentInstanceState::Suspended
                )
            {
                rejected.push(reject("component.metadata_rejection.invalid_record"));
                continue;
            }
            if !seen_ids.insert(persisted.record.instance_id.clone()) {
                rejected.push(reject("component.metadata_rejection.duplicate_instance"));
                continue;
            }
            if matches!(
                persisted.record.state,
                ComponentInstanceState::PendingDestroy | ComponentInstanceState::Destroyed
            ) {
                rejected.push(reject("component.metadata_rejection.terminal_lifecycle"));
                continue;
            }
            if let Some(reason) = preserved_deferrals.get(&persisted.record.instance_id) {
                defer_metadata_record(&mut deferred, &mut deferrals, persisted, reason.clone());
                continue;
            }
            let pinned_source = self.sources.instance_binding(&persisted.record)?;
            let needs_source = pinned_source.is_none()
                && self
                    .authors
                    .manifest(&persisted.record.component_id)
                    .is_none();
            if needs_source && !source_scopes.contains_key(&persisted.record.workspace_id) {
                source_scopes.insert(
                    persisted.record.workspace_id.clone(),
                    lookup_source(person_id, &persisted.record.workspace_id),
                );
            }
            let source_scope = match needs_source
                .then(|| source_scopes.get(&persisted.record.workspace_id))
                .flatten()
            {
                Some(Ok(Some(source))) => {
                    if source.owner().person_id != person_id
                        || source.owner().workspace_id != persisted.record.workspace_id
                    {
                        return Err("component.source_context_mismatch");
                    }
                    Some(source)
                }
                Some(Ok(None)) => {
                    defer_metadata_record(
                        &mut deferred,
                        &mut deferrals,
                        persisted,
                        MetadataSourceDeferral::NotBound,
                    );
                    continue;
                }
                Some(Err(error)) if metadata_source_error_is_unavailable(error) => {
                    defer_metadata_record(
                        &mut deferred,
                        &mut deferrals,
                        persisted,
                        MetadataSourceDeferral::Unavailable(*error),
                    );
                    continue;
                }
                Some(Err(error)) => return Err(*error),
                None => None,
            };
            if source_scope
                .is_some_and(|source| source.is_confirmed_absent(&persisted.record.component_id))
            {
                rejected.push(reject(
                    "component.metadata_rejection.source_confirmed_absent",
                ));
                continue;
            }
            let author = pinned_source
                .as_ref()
                .map(|source| source.version().author())
                .or_else(|| {
                    source_scope
                        .and_then(|source| source.authors.manifest(&persisted.record.component_id))
                })
                .or_else(|| self.authors.manifest(&persisted.record.component_id));
            let Some(author) = author else {
                if let Some(error) = source_scope
                    .and_then(|source| source.unavailable().get(&persisted.record.component_id))
                    && metadata_source_error_is_scope_error(error)
                {
                    return Err(*error);
                }
                let reason = source_scope
                    .and_then(|source| source.unavailable().get(&persisted.record.component_id))
                    .map_or(MetadataSourceDeferral::AuthorUnavailable, |reason| {
                        MetadataSourceDeferral::Unavailable(*reason)
                    });
                defer_metadata_record(&mut deferred, &mut deferrals, persisted, reason);
                continue;
            };
            if author.instance_rules.scope == ComponentInstanceScope::DesktopSession
                || !matches!(
                    author.instance_rules.instance_persistence,
                    ComponentInstancePersistence::Metadata | ComponentInstancePersistence::Durable
                )
            {
                rejected.push(reject("component.metadata_rejection.persistence_policy"));
                continue;
            }
            let component_available = if pinned_source.is_some() {
                true
            } else if let Some(source) = source_scope {
                let raw = source
                    .registry
                    .snapshot()
                    .map_err(|_| "component.catalog_unavailable")?;
                source
                    .registry
                    .resolve(&raw.catalog, &persisted.record.component_id)
                    .is_ok_and(|component| component.enabled)
            } else {
                self.registry
                    .resolve(&catalog.catalog, &persisted.record.component_id)
                    .is_ok_and(|component| component.enabled)
            };
            if !component_available {
                defer_metadata_record(
                    &mut deferred,
                    &mut deferrals,
                    persisted,
                    MetadataSourceDeferral::ComponentUnavailable,
                );
                continue;
            }
            let scope_key = match author.instance_rules.scope {
                ComponentInstanceScope::Person => person_id.to_owned(),
                ComponentInstanceScope::Workspace => persisted.record.workspace_id.clone(),
                ComponentInstanceScope::DesktopSession => unreachable!(),
            };
            let count_key = (persisted.record.component_id.clone(), scope_key);
            let count = scope_counts.get(&count_key).copied().unwrap_or_default();
            if count >= persistence_policy_limit(&author.instance_rules.cardinality) {
                rejected.push(reject(
                    "component.metadata_rejection.instance_limit_reached",
                ));
                continue;
            }
            *scope_counts.entry(count_key).or_default() += 1;
            accepted.push(persisted);
        }
        accepted.sort_by(|left, right| left.record.instance_id.cmp(&right.record.instance_id));
        deferred.sort_by(|left, right| left.record.instance_id.cmp(&right.record.instance_id));
        Ok(PersistenceNormalization {
            records: accepted,
            deferred,
            deferrals,
            rejected,
        })
    }

    fn ensure_person_scope_create_capacity(
        &self,
        person_id: &str,
        component_id: &str,
        author: Option<&ComponentAuthorManifest>,
    ) -> Result<(), &'static str> {
        let Some(author) = author else {
            return Ok(());
        };
        if author.instance_rules.scope != ComponentInstanceScope::Person {
            return Ok(());
        }
        let current = self
            .instances
            .list()
            .map_err(|_| "component.metadata_snapshot_unavailable")?
            .into_iter()
            .filter(|record| {
                record.person_id == person_id
                    && record.component_id == component_id
                    && record.state != ComponentInstanceState::Destroyed
            })
            .count();
        if author.instance_rules.cardinality == ComponentInstancePolicy::Singleton && current > 0 {
            return Ok(());
        }
        let deferred = self
            .deferred_metadata_sources
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .cloned()
            .unwrap_or_default();
        let dormant = self
            .dormant_records
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?
            .get(person_id)
            .into_iter()
            .flatten()
            .filter(|record| {
                record.record.component_id == component_id
                    && record.record.state != ComponentInstanceState::Destroyed
                    && !deferred.contains_key(&record.record.instance_id)
            })
            .count();
        if current.saturating_add(dormant)
            >= persistence_policy_limit(&author.instance_rules.cardinality)
        {
            return Err("component.instance_create_capacity_reached");
        }
        Ok(())
    }

    pub fn catalog_snapshot(&self) -> Result<ComponentCatalogSnapshot, &'static str> {
        let snapshot = self
            .registry
            .snapshot()
            .map_err(|_| "component.catalog_unavailable")?;
        self.authors
            .enrich_snapshot(snapshot)
            .map_err(|_| "component.author_catalog_unavailable")
    }

    pub(crate) fn catalog_snapshot_for_scope(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<ComponentCatalogSnapshot, &'static str> {
        match self.source_snapshot_for_scope(person_id, workspace_id)? {
            Some(source) => Ok(source.catalog().clone()),
            None => self.catalog_snapshot(),
        }
    }

    pub(crate) fn handle_activation_list(
        &self,
        request: CommandEnvelope<ComponentActivationListRequest>,
        identity: &crate::auth::DesktopIdentityState,
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<CommandResponseEnvelope<ComponentActivationProjection>, &'static str> {
        let trace = validate_request(&request, crate::component_activation::LIST_COMMAND)?;
        let _operation = self.component_operation.read().map_err(|_| "component.operation_state_unavailable")?;
        identity.check_interconnect_scope(scope)?;
        let native = &scope.native;
        let catalog = self.catalog_snapshot_for_scope(&native.owner_person_id, &native.personal_workspace_id)?;
        let projection = self.activation_projection(&native.owner_person_id, &native.personal_workspace_id, catalog)?;
        identity.check_interconnect_scope(scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, projection)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub(crate) fn handle_activation_set(
        &self,
        request: CommandEnvelope<ComponentActivationSetRequest>,
        identity: &crate::auth::DesktopIdentityState,
        scope: &crate::auth::AuthenticatedInterconnectScope,
    ) -> Result<CommandResponseEnvelope<ComponentActivationProjection>, &'static str> {
        let trace = validate_request(&request, crate::component_activation::SET_COMMAND)?;
        request.payload.catalog.validate().map_err(|_| "component.activation_request_invalid")?;
        let _operation = self.component_operation.write().map_err(|_| "component.operation_state_unavailable")?;
        identity.check_interconnect_scope(scope)?;
        let native = &scope.native;
        let catalog = self.catalog_snapshot_for_scope(&native.owner_person_id, &native.personal_workspace_id)?;
        if request.payload.catalog != catalog.catalog {
            return Err("component.catalog_stale");
        }
        if !catalog.components.iter().any(|component| component.component_id == request.payload.component_id) {
            return Err("component.activation_component_unavailable");
        }
        let person = &native.owner_person_id;
        self.commands.activation().set(person, &request.payload.component_id,
            request.payload.expected_revision, request.payload.enabled,
            || identity.enter_interconnect_commit(scope),
        )?;
        let projection = self.activation_projection(person, &native.personal_workspace_id, catalog)
            .map_err(|_| "component.activation_write_outcome_unknown")?;
        identity.check_interconnect_scope(scope).map_err(|_| "component.activation_write_outcome_unknown")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, projection)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn activation_projection(
        &self,
        person_id: &str,
        workspace_id: &str,
        catalog: ComponentCatalogSnapshot,
    ) -> Result<ComponentActivationProjection, &'static str> {
        let source = self.source_snapshot_for_scope(person_id, workspace_id)?;
        if source.as_ref().is_some_and(|source| source.catalog().catalog != catalog.catalog) {
            return Err("component.catalog_stale");
        }
        let registry = source.as_ref().map_or(&self.registry, |source| &source.registry);
        let binding = registry.snapshot().map_err(|_| "component.catalog_unavailable")?.catalog;
        self.commands.activation().with_snapshot(person_id, |snapshot| {
            let components = catalog.components.into_iter().map(|component| {
                let preferred = snapshot.decision(&component.component_id).enabled;
                let registered = registry.resolve(&binding, &component.component_id)
                    .map_err(|_| "component.catalog_unavailable")?;
                let available = self.dependencies.resolve(&registered.manifest)
                    .map_err(|_| "component.dependency_inventory_invalid")?.ready;
                let reason = component_activation_reason(preferred, component.enabled, available);
                Ok(ComponentActivationItem {
                    component_id: component.component_id,
                    component_version: component.component_version,
                    display_name: component.display_name,
                    provider_id: component.provider_id,
                    trust_level: component.trust_level,
                    desired_enabled: preferred,
                    effective_enabled: reason.is_none(),
                    reason,
                })
            }).collect::<Result<_, &'static str>>()?;
            Ok(ComponentActivationProjection { catalog: catalog.catalog, revision: snapshot.revision, components })
        })
    }

    pub(crate) fn handle_local_catalog(
        &self,
        request: CommandEnvelope<ComponentCatalogRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentCatalogSnapshot>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_CATALOG_COMMAND)?;
        let catalog = self.catalog_snapshot_for_scope(&person_id, &workspace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, catalog)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_catalog(
        &self,
        request: CommandEnvelope<ComponentCatalogRequest>,
        authenticated: bool,
    ) -> Result<CommandResponseEnvelope<ComponentCatalogSnapshot>, &'static str> {
        require_authenticated(authenticated)?;
        let trace = validate_request(&request, COMPONENT_CATALOG_COMMAND)?;
        let catalog = self.catalog_snapshot()?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, catalog)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_create(
        &self,
        request: CommandEnvelope<ComponentInstanceCreateRequest>,
        context: Option<(String, String)>,
    ) -> Result<
        CommandResponseEnvelope<ComponentInstanceCreateResult>,
        ComponentInstanceCreateFailure,
    > {
        self.handle_create_internal(request, context, None)
    }

    pub(crate) fn handle_transient_create(
        &self,
        request: CommandEnvelope<ComponentInstanceCreateRequest>,
        context: Option<(String, String)>,
        reservation_owner: &str,
    ) -> Result<
        CommandResponseEnvelope<ComponentInstanceCreateResult>,
        ComponentInstanceCreateFailure,
    > {
        self.handle_create_internal(request, context, Some(reservation_owner))
    }

    fn handle_create_internal(
        &self,
        request: CommandEnvelope<ComponentInstanceCreateRequest>,
        context: Option<(String, String)>,
        reservation_owner: Option<&str>,
    ) -> Result<
        CommandResponseEnvelope<ComponentInstanceCreateResult>,
        ComponentInstanceCreateFailure,
    > {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_INSTANCE_CREATE_COMMAND)?;
        self.commands.activation().require_enabled(&person_id, &request.payload.component_id)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let _metadata_operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        let before = self
            .instances
            .snapshot_person(&person_id)
            .map_err(|_| "component.metadata_snapshot_unavailable")?;
        let source = self.source_snapshot_for_scope(&person_id, &workspace_id)?;
        let registry = source
            .as_ref()
            .map_or(&self.registry, |source| &source.registry);
        let public_snapshot = match &source {
            Some(source) => source.catalog().clone(),
            None => self.catalog_snapshot()?,
        };
        let capacity_limit = public_snapshot
            .components
            .iter()
            .find(|component| component.component_id == request.payload.component_id)
            .map(|component| persistence_policy_limit(&component.instance_policy))
            .ok_or("component.instance_create_component_unavailable")?;
        if request.payload.catalog != public_snapshot.catalog {
            return Err("component.catalog_stale".into());
        }
        let mut internal_request = request.payload.clone();
        internal_request.catalog = registry
            .snapshot()
            .map_err(|_| "component.catalog_unavailable")?
            .catalog;
        let create_author = source
            .as_ref()
            .map_or(&self.authors, |source| &source.authors)
            .manifest(&internal_request.component_id);
        self.ensure_person_scope_create_capacity(
            &person_id,
            &internal_request.component_id,
            create_author,
        )
        .map_err(|code| {
            if code == "component.instance_create_capacity_reached" {
                ComponentInstanceCreateFailure::capacity(capacity_limit)
            } else {
                code.into()
            }
        })?;
        let result = if let Some(reservation_owner) = reservation_owner {
            self.instances.create_transient(
                registry,
                &internal_request,
                &TrustedComponentInstanceContext {
                    person_id: person_id.clone(),
                    workspace_id: workspace_id.clone(),
                    desktop_session_id: "desktop-personal".to_owned(),
                    created_at_unix_ms: unix_time_ms()?,
                },
                &self.dependencies,
                reservation_owner,
            )
        } else {
            self.instances.create(
                registry,
                &internal_request,
                &TrustedComponentInstanceContext {
                    person_id: person_id.clone(),
                    workspace_id: workspace_id.clone(),
                    desktop_session_id: "desktop-personal".to_owned(),
                    created_at_unix_ms: unix_time_ms()?,
                },
                &self.dependencies,
            )
        }
        .map_err(|error| {
            let code = map_instance_create_error(error.kind());
            if code == "component.instance_create_capacity_reached" {
                ComponentInstanceCreateFailure::capacity(capacity_limit)
            } else {
                code.into()
            }
        })?;
        if result.dependencies.ready
            && let Some(instance) = &result.instance
        {
            if let Some(source) = &source {
                if let Err(error) = self.sources.bind_created_instance(source, instance) {
                    self.restore_transaction_snapshot(&person_id, before.clone())?;
                    return Err(error.into());
                }
            }
            let runtime_create = match self.runtime.create_or_reuse(&InstanceCreateRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                owner_kind: InstanceOwnerKind::Component,
                owner_id: instance.component_id.clone(),
                instance_id: instance.instance_id.clone(),
                person_id: instance.person_id.clone(),
                workspace_id: instance.workspace_id.clone(),
            }) {
                Ok(created) => created,
                Err(_) => {
                    self.restore_transaction_snapshot(&person_id, before.clone())?;
                    if result.status == yichen_contracts::ComponentInstanceCreateStatus::Created {
                        self.sources.finalize_instance(instance, true)?;
                    }
                    return Err("component.instance_runtime_create_failed".into());
                }
            };
            if self
                .commands
                .allow_instance(&instance.instance_id, &instance.person_id)
                .is_err()
            {
                if runtime_create.disposition == InstanceCreateDisposition::Created {
                    let _ = self.runtime.remove_instance(
                        &instance.instance_id,
                        &instance.person_id,
                        &instance.workspace_id,
                    );
                }
                self.restore_transaction_snapshot(&person_id, before.clone())?;
                if result.status == yichen_contracts::ComponentInstanceCreateStatus::Created {
                    self.sources.finalize_instance(instance, true)?;
                }
                return Err("component.instance_command_registration_failed".into());
            }
        }
        if reservation_owner.is_none() && self.persist_person(&person_id).is_err() {
            if let Some(instance) = &result.instance
                && result.status == yichen_contracts::ComponentInstanceCreateStatus::Created
            {
                let _ = self.commands.clear_instance(&instance.instance_id);
                let _ = self.runtime.remove_instance(
                    &instance.instance_id,
                    &instance.person_id,
                    &instance.workspace_id,
                );
            }
            self.restore_transaction_snapshot(&person_id, before)?;
            if let Some(instance) = &result.instance
                && result.status == yichen_contracts::ComponentInstanceCreateStatus::Created
            {
                self.sources.finalize_instance(instance, true)?;
            }
            return Err("component.metadata_write_failed".into());
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable".into())
    }

    pub fn handle_instance_list(
        &self,
        request: CommandEnvelope<ComponentInstanceListRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentInstanceListResult>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_INSTANCE_LIST_COMMAND)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let mut instances = self
            .instances
            .list_available()
            .map_err(|_| "component.instance_list_failed")?
            .into_iter()
            .filter(|instance| {
                instance.person_id == person_id && instance.workspace_id == workspace_id
            })
            .collect::<Vec<_>>();
        instances.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));
        let result = ComponentInstanceListResult { instances };
        result
            .validate()
            .map_err(|_| "component.instance_list_invalid")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_instance_metadata_update(
        &self,
        request: CommandEnvelope<ComponentInstanceMetadataUpdateRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentInstanceMetadataUpdateResult>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_INSTANCE_METADATA_UPDATE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "component.instance_metadata_invalid")?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let _metadata_operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        let before = self
            .instances
            .snapshot_person(&person_id)
            .map_err(|_| "component.metadata_snapshot_unavailable")?;
        let current = self
            .instances
            .get_available(&request.payload.instance_id)
            .map_err(|_| "component.instance_metadata_not_found")?;
        if current.person_id != person_id || current.workspace_id != workspace_id {
            return Err("component.instance_context_mismatch");
        }
        let instance = self
            .instances
            .update_metadata(
                &request.payload.instance_id,
                request.payload.expected_revision,
                request.payload.instance_label.as_deref(),
            )
            .map_err(|error| map_instance_metadata_update_error(error.kind()))?;
        if instance != current && self.persist_person(&person_id).is_err() {
            self.restore_transaction_snapshot(&person_id, before)?;
            return Err("component.metadata_write_failed");
        }
        let result = ComponentInstanceMetadataUpdateResult { instance };
        result
            .validate()
            .map_err(|_| "component.instance_metadata_result_invalid")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_instance_control(
        &self,
        request: CommandEnvelope<ComponentInstanceControlRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentInstanceControlResult>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .write()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_INSTANCE_CONTROL_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "component.instance_control_invalid")?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let _metadata_operation = self
            .metadata_operation
            .lock()
            .map_err(|_| "component.metadata_state_unavailable")?;
        let before = self
            .instances
            .snapshot_person(&person_id)
            .map_err(|_| "component.metadata_snapshot_unavailable")?;
        let current = self
            .instances
            .get_available(&request.payload.instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if current.person_id != person_id || current.workspace_id != workspace_id {
            return Err("component.instance_context_mismatch");
        }
        let runtime_entry = self
            .runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: current.instance_id.clone(),
                person_id: person_id.clone(),
                workspace_id: workspace_id.clone(),
            })
            .map_err(|_| "component.instance_runtime_unavailable")?;
        let runtime_revision = |expected_revision| InstanceRevisionRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: current.instance_id.clone(),
            person_id: person_id.clone(),
            workspace_id: workspace_id.clone(),
            expected_revision,
        };
        let mut committed_retirement = None;
        let (instance, released_bindings) = match request.payload.action {
            ComponentInstanceControlAction::Suspend => {
                let instance = self
                    .instances
                    .suspend(
                        &request.payload.instance_id,
                        request.payload.expected_revision,
                    )
                    .map_err(|error| map_instance_control_error(error.kind()))?;
                if self.persist_person(&person_id).is_err() {
                    self.restore_transaction_snapshot(&person_id, before)?;
                    return Err("component.metadata_write_failed");
                }
                if self
                    .runtime
                    .suspend(&runtime_revision(runtime_entry.instance.revision))
                    .is_err()
                {
                    self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                    return Err("component.instance_runtime_suspend_failed");
                }
                let released = match self.bindings.reconcile_instances(&self.instances) {
                    Ok(released) => released,
                    Err(_) => {
                        let _ = self
                            .runtime
                            .restore_entry_for_rollback(runtime_entry.clone());
                        self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                        return Err("component.view_reconcile_failed");
                    }
                };
                (instance, released)
            }
            ComponentInstanceControlAction::Resume => {
                let instance = self
                    .instances
                    .resume(
                        &request.payload.instance_id,
                        request.payload.expected_revision,
                    )
                    .map_err(|error| map_instance_control_error(error.kind()))?;
                if self.persist_person(&person_id).is_err() {
                    self.restore_transaction_snapshot(&person_id, before)?;
                    return Err("component.metadata_write_failed");
                }
                if self
                    .runtime
                    .resume(&runtime_revision(runtime_entry.instance.revision))
                    .is_err()
                {
                    self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                    return Err("component.instance_runtime_resume_failed");
                }
                (instance, Vec::new())
            }
            ComponentInstanceControlAction::Destroy => {
                if current.revision != request.payload.expected_revision {
                    return Err("component.instance_control_revision_conflict");
                }
                self.sources.prepare_instance_retirement(&current)?;
                let content_rollback = self
                    .content
                    .snapshot_instance_for_rollback(&request.payload.instance_id)?;
                let command_rollback = self
                    .commands
                    .snapshot_instance_for_rollback(&request.payload.instance_id)?;
                let pending = self
                    .instances
                    .mark_pending_destroy(
                        &request.payload.instance_id,
                        request.payload.expected_revision,
                    )
                    .map_err(|error| map_instance_control_error(error.kind()))?;
                let destroyed = self
                    .instances
                    .commit_destroy(&pending.instance_id, pending.revision)
                    .map_err(|error| map_instance_control_error(error.kind()))?;
                if self.persist_person(&person_id).is_err() {
                    self.restore_transaction_snapshot(&person_id, before)?;
                    return Err("component.metadata_write_failed");
                }
                let released = match self.bindings.reconcile_instances(&self.instances) {
                    Ok(released) => released,
                    Err(_) => {
                        self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                        return Err("component.view_reconcile_failed");
                    }
                };
                let runtime_pending = match self
                    .runtime
                    .mark_pending_destroy(&runtime_revision(runtime_entry.instance.revision))
                {
                    Ok(pending) => pending,
                    Err(_) => {
                        let _ = self.bindings.restore_released_for_rollback(&released);
                        self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                        return Err("component.instance_runtime_destroy_prepare_failed");
                    }
                };
                if self
                    .runtime
                    .commit_destroy(&runtime_revision(runtime_pending.instance.revision))
                    .is_err()
                {
                    let _ = self
                        .runtime
                        .restore_entry_for_rollback(runtime_entry.clone());
                    let _ = self.bindings.restore_released_for_rollback(&released);
                    self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                    return Err("component.instance_runtime_destroy_failed");
                }
                if self.content.clear_instance(&destroyed.instance_id).is_err()
                    || self
                        .commands
                        .clear_instance(&destroyed.instance_id)
                        .is_err()
                {
                    let _ = self
                        .content
                        .restore_instance_for_rollback(&destroyed.instance_id, content_rollback);
                    let _ = self
                        .commands
                        .restore_instance_for_rollback(&destroyed.instance_id, command_rollback);
                    let _ = self
                        .runtime
                        .restore_entry_for_rollback(runtime_entry.clone());
                    let _ = self.bindings.restore_released_for_rollback(&released);
                    self.rollback_persisted_person(&person_id, &workspace_id, before)?;
                    return Err("component.instance_destroy_cleanup_failed");
                }
                committed_retirement = Some(self.sources.finalize_instance(&destroyed, false));
                (destroyed, released)
            }
        };
        let result = ComponentInstanceControlResult {
            instance,
            released_bindings,
        };
        drop(_metadata_operation);
        drop(_component_operation);
        if let Some(source_result) = committed_retirement {
            self.complete_instance_retirement(&result.instance, source_result)?;
        }
        result
            .validate()
            .map_err(|_| "component.instance_control_result_invalid")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_status_get(
        &self,
        request: CommandEnvelope<ComponentInstanceStatusGetRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<InstanceRuntimeEntry>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_INSTANCE_STATUS_GET_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "component.instance_status_request_invalid")?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let entry = self
            .runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: request.payload.instance_id.clone(),
                person_id,
                workspace_id,
            })
            .map_err(|error| map_status_get_runtime_error(error.kind()))?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, entry)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_status_publish(
        &self,
        request: CommandEnvelope<ComponentInstanceStatusPublishRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<InstanceRuntimeEntry>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_INSTANCE_STATUS_PUBLISH_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "component.instance_status_request_invalid")?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let instance = self
            .instances
            .get(&request.payload.instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err("component.instance_context_mismatch");
        }
        if let Some(source) = self.sources.instance_binding(&instance)? {
            source.version().validate_status(&request.payload.status)?;
        } else if let Some(manifest) = self.author_for_instance(&instance)? {
            validate_author_status(&manifest, &request.payload.status)?;
        }
        let entry = self
            .runtime
            .publish_status(&InstanceStatusPublishRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: request.payload.instance_id.clone(),
                person_id,
                workspace_id,
                expected_revision: request.payload.expected_runtime_revision,
                status: request.payload.status.clone(),
            })
            .map_err(|error| map_status_publish_runtime_error(error.kind()))?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, entry)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_content_get(
        &self,
        request: CommandEnvelope<ComponentContentGetRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentContentState>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_CONTENT_GET_COMMAND)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let state = self
            .content
            .get(&request.payload, &person_id, &workspace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, state)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_content_publish(
        &self,
        request: CommandEnvelope<ComponentContentPublishRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentContentState>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_CONTENT_PUBLISH_COMMAND)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let state = self
            .content
            .publish(&request.payload, &person_id, &workspace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, state)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_content_patch_reject(
        &self,
        request: CommandEnvelope<ComponentContentPatchRejectRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentContentState>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_CONTENT_PATCH_REJECT_COMMAND)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let state = self
            .content
            .reject_patch(&request.payload, &person_id, &workspace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, state)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_command_pull(
        &self,
        request: CommandEnvelope<ComponentInstanceCommandPullRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentInstanceCommandPullResult>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(
            &request,
            yichen_contracts::COMPONENT_INSTANCE_COMMAND_PULL_COMMAND,
        )?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let result = self
            .commands
            .pull(&request.payload, &person_id, &workspace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_command_ack(
        &self,
        request: CommandEnvelope<ComponentInstanceCommandAckRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentInstanceCommandAckResult>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(
            &request,
            yichen_contracts::COMPONENT_INSTANCE_COMMAND_ACK_COMMAND,
        )?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let result = self
            .commands
            .acknowledge(&request.payload, &person_id, &workspace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_activate(
        &self,
        request: CommandEnvelope<ComponentViewActivateRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
        self.handle_activate_internal(request, context, None)
    }

    pub(crate) fn handle_resource_reserved_activate(
        &self,
        request: CommandEnvelope<ComponentViewActivateRequest>,
        context: Option<(String, String)>,
        reservation_owner: &str,
    ) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
        self.handle_activate_internal(request, context, Some(reservation_owner))
    }

    fn handle_activate_internal(
        &self,
        request: CommandEnvelope<ComponentViewActivateRequest>,
        context: Option<(String, String)>,
        reservation_owner: Option<&str>,
    ) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_VIEW_ACTIVATE_COMMAND)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let instance = self
            .instances
            .get(&request.payload.instance_id)
            .map_err(|_| "component.instance_unavailable")?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err("component.instance_unavailable");
        }
        self.commands.activation().require_enabled(&person_id, &instance.component_id)?;
        let style = if let Some(source) = self.sources.instance_binding(&instance)? {
            source.require_new_admission()?;
            source.resolve_style(&request.payload.view_id, &request.payload.viewport_style_id)?
        } else if crate::component_blank::reserved(&instance.component_id) {
            self.source_snapshot_for_scope(&person_id,&workspace_id)?.ok_or("component.blank_unavailable")?.authors
                .resolve_style(&instance.component_id,&request.payload.view_id,&request.payload.viewport_style_id)
                .map_err(|_| "component.viewport_style_unavailable")?
        } else {
            let catalog = self.catalog_snapshot()?;
            self.authors
                .resolve_style(
                    &instance.component_id,
                    &request.payload.view_id,
                    &request.payload.viewport_style_id,
                )
                .or_else(|_| {
                    catalog
                        .components
                        .iter()
                        .find(|component| component.component_id == instance.component_id)
                        .into_iter()
                        .flat_map(|component| component.viewport_styles.iter())
                        .find(|style| {
                            style.viewport_style_id == request.payload.viewport_style_id
                                && style.supported_view_ids.contains(&request.payload.view_id)
                        })
                        .cloned()
                        .ok_or(yichen_components::ComponentAuthoringError::StyleUnknown)
                })
                .map_err(|_| "component.viewport_style_unavailable")?
        };
        let view_context = TrustedComponentViewContext {
            person_id,
            workspace_id,
            desktop_session_id: "desktop-personal".to_owned(),
        };
        let binding = match reservation_owner {
            Some(owner) => self.bindings.activate_reserved(
                &self.instances,
                &request.payload,
                &view_context,
                &style,
                owner,
            ),
            None => {
                self.bindings
                    .activate(&self.instances, &request.payload, &view_context, &style)
            }
        }
        .map_err(|error| map_view_binding_error(error.kind()))?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, binding)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_release(
        &self,
        request: CommandEnvelope<ComponentViewReleaseRequest>,
        context: Option<(String, String)>,
    ) -> Result<CommandResponseEnvelope<ComponentViewBinding>, &'static str> {
        let (person_id, workspace_id) = context.ok_or("identity.authentication_required")?;
        let _component_operation = self
            .component_operation
            .read()
            .map_err(|_| "component.operation_state_unavailable")?;
        let trace = validate_request(&request, COMPONENT_VIEW_RELEASE_COMMAND)?;
        self.ensure_person_loaded(&person_id, &workspace_id)?;
        let (_, instance_id) = self
            .bindings
            .diagnostic_owner(&request.payload.binding_id)
            .map_err(|_| "component.view_unavailable")?
            .ok_or("component.view_binding_not_found")?;
        let instance = self
            .instances
            .get(&instance_id)
            .map_err(|_| "component.view_instance_not_found")?;
        if instance.person_id != person_id || instance.workspace_id != workspace_id {
            return Err("component.view_access_denied");
        }
        let released = self
            .bindings
            .release(
                &request.payload,
                &TrustedComponentViewContext {
                    person_id,
                    workspace_id,
                    desktop_session_id: "desktop-personal".to_owned(),
                },
            )
            .map_err(|error| map_view_binding_error(error.kind()))?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, released)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }
}

const fn metadata_rejection_cause(reason: ComponentInstanceRestoreRejectionReason) -> &'static str {
    match reason {
        ComponentInstanceRestoreRejectionReason::InvalidRecord => {
            "component.metadata_rejection.invalid_record"
        }
        ComponentInstanceRestoreRejectionReason::ContextMismatch => {
            "component.metadata_rejection.context_mismatch"
        }
        ComponentInstanceRestoreRejectionReason::DuplicateInstance => {
            "component.metadata_rejection.duplicate_instance"
        }
        ComponentInstanceRestoreRejectionReason::ComponentUnavailable => {
            "component.metadata_rejection.component_unavailable"
        }
        ComponentInstanceRestoreRejectionReason::ComponentVersionMismatch => {
            "component.metadata_rejection.component_version_mismatch"
        }
        ComponentInstanceRestoreRejectionReason::DependencyUnavailable => {
            "component.metadata_rejection.dependency_unavailable"
        }
        ComponentInstanceRestoreRejectionReason::RevisionExhausted => {
            "component.metadata_rejection.revision_exhausted"
        }
        ComponentInstanceRestoreRejectionReason::InstanceLimitReached => {
            "component.metadata_rejection.instance_limit_reached"
        }
        ComponentInstanceRestoreRejectionReason::TerminalLifecycle => {
            "component.metadata_rejection.terminal_lifecycle"
        }
    }
}

const fn persistence_policy_limit(policy: &ComponentInstancePolicy) -> usize {
    match policy {
        ComponentInstancePolicy::Singleton => 1,
        ComponentInstancePolicy::Multi => COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE,
        ComponentInstancePolicy::Limited { max_instances } => *max_instances as usize,
    }
}

const fn map_instance_create_error(kind: ComponentInstanceManagerErrorKind) -> &'static str {
    match kind {
        ComponentInstanceManagerErrorKind::InstanceLimitReached => {
            "component.instance_create_capacity_reached"
        }
        ComponentInstanceManagerErrorKind::ComponentDisabled => {
            "component.instance_create_component_disabled"
        }
        ComponentInstanceManagerErrorKind::InstanceIdCollision
        | ComponentInstanceManagerErrorKind::RevisionConflict => {
            "component.instance_create_conflict"
        }
        ComponentInstanceManagerErrorKind::LockPoisoned
        | ComponentInstanceManagerErrorKind::ComponentUnavailable => {
            "component.instance_create_unavailable"
        }
        ComponentInstanceManagerErrorKind::InstanceUnknown
        | ComponentInstanceManagerErrorKind::InstanceNotActive
        | ComponentInstanceManagerErrorKind::RevisionExhausted
        | ComponentInstanceManagerErrorKind::InvalidTransition => {
            "component.instance_create_invalid_state"
        }
        ComponentInstanceManagerErrorKind::InvalidRequest
        | ComponentInstanceManagerErrorKind::InvalidContext
        | ComponentInstanceManagerErrorKind::InvalidDependencyInventory
        | ComponentInstanceManagerErrorKind::ViewUnknown => {
            "component.instance_create_invalid_request"
        }
    }
}

const fn map_status_get_runtime_error(kind: InstanceRuntimeErrorKind) -> &'static str {
    match kind {
        InstanceRuntimeErrorKind::InstanceUnknown => "component.instance_status_not_found",
        InstanceRuntimeErrorKind::AccessDenied => "component.instance_status_access_denied",
        InstanceRuntimeErrorKind::InvalidTransition
        | InstanceRuntimeErrorKind::InvalidState
        | InstanceRuntimeErrorKind::RevisionExhausted
        | InstanceRuntimeErrorKind::InstanceIdConflict => "component.instance_status_invalid_state",
        InstanceRuntimeErrorKind::InvalidRequest => "component.instance_status_invalid_request",
        InstanceRuntimeErrorKind::CapacityReached
        | InstanceRuntimeErrorKind::RevisionConflict
        | InstanceRuntimeErrorKind::LockPoisoned => "component.instance_status_unavailable",
    }
}

const fn map_status_publish_runtime_error(kind: InstanceRuntimeErrorKind) -> &'static str {
    match kind {
        InstanceRuntimeErrorKind::RevisionConflict => "component.instance_status_revision_conflict",
        InstanceRuntimeErrorKind::CapacityReached => "component.instance_status_capacity_reached",
        InstanceRuntimeErrorKind::InstanceUnknown => "component.instance_status_not_found",
        InstanceRuntimeErrorKind::AccessDenied => "component.instance_status_access_denied",
        InstanceRuntimeErrorKind::RevisionExhausted => {
            "component.instance_status_revision_exhausted"
        }
        InstanceRuntimeErrorKind::InvalidRequest => "component.instance_status_invalid_request",
        InstanceRuntimeErrorKind::InstanceIdConflict
        | InstanceRuntimeErrorKind::InvalidTransition
        | InstanceRuntimeErrorKind::InvalidState => "component.instance_status_invalid_state",
        InstanceRuntimeErrorKind::LockPoisoned => "component.instance_status_unavailable",
    }
}

const fn map_instance_control_error(kind: ComponentInstanceManagerErrorKind) -> &'static str {
    match kind {
        ComponentInstanceManagerErrorKind::RevisionConflict => {
            "component.instance_control_revision_conflict"
        }
        ComponentInstanceManagerErrorKind::InstanceUnknown => {
            "component.instance_control_not_found"
        }
        ComponentInstanceManagerErrorKind::InstanceLimitReached => {
            "component.instance_control_capacity_reached"
        }
        ComponentInstanceManagerErrorKind::RevisionExhausted => {
            "component.instance_control_revision_exhausted"
        }
        ComponentInstanceManagerErrorKind::InstanceNotActive
        | ComponentInstanceManagerErrorKind::InvalidTransition => {
            "component.instance_control_invalid_state"
        }
        ComponentInstanceManagerErrorKind::LockPoisoned => "component.instance_control_unavailable",
        ComponentInstanceManagerErrorKind::InvalidRequest
        | ComponentInstanceManagerErrorKind::InvalidContext
        | ComponentInstanceManagerErrorKind::InvalidDependencyInventory
        | ComponentInstanceManagerErrorKind::ComponentUnavailable
        | ComponentInstanceManagerErrorKind::ComponentDisabled
        | ComponentInstanceManagerErrorKind::ViewUnknown
        | ComponentInstanceManagerErrorKind::InstanceIdCollision => {
            "component.instance_control_invalid_request"
        }
    }
}

const fn map_instance_metadata_update_error(
    kind: ComponentInstanceManagerErrorKind,
) -> &'static str {
    match kind {
        ComponentInstanceManagerErrorKind::RevisionConflict => {
            "component.instance_metadata_revision_conflict"
        }
        ComponentInstanceManagerErrorKind::InstanceUnknown => {
            "component.instance_metadata_not_found"
        }
        ComponentInstanceManagerErrorKind::RevisionExhausted => {
            "component.instance_metadata_revision_exhausted"
        }
        ComponentInstanceManagerErrorKind::InvalidTransition
        | ComponentInstanceManagerErrorKind::InstanceNotActive => {
            "component.instance_metadata_invalid_state"
        }
        ComponentInstanceManagerErrorKind::LockPoisoned => {
            "component.instance_metadata_unavailable"
        }
        ComponentInstanceManagerErrorKind::InvalidRequest
        | ComponentInstanceManagerErrorKind::InvalidContext
        | ComponentInstanceManagerErrorKind::InvalidDependencyInventory
        | ComponentInstanceManagerErrorKind::ComponentUnavailable
        | ComponentInstanceManagerErrorKind::ComponentDisabled
        | ComponentInstanceManagerErrorKind::InstanceLimitReached
        | ComponentInstanceManagerErrorKind::ViewUnknown
        | ComponentInstanceManagerErrorKind::InstanceIdCollision => {
            "component.instance_metadata_invalid"
        }
    }
}

pub(crate) const fn map_view_binding_error(kind: ComponentViewBindingErrorKind) -> &'static str {
    match kind {
        ComponentViewBindingErrorKind::InstanceRevisionConflict => {
            "component.view_instance_revision_conflict"
        }
        ComponentViewBindingErrorKind::BindingRevisionConflict => {
            "component.view_binding_revision_conflict"
        }
        ComponentViewBindingErrorKind::InstanceUnavailable => "component.view_instance_not_found",
        ComponentViewBindingErrorKind::BindingUnknown => "component.view_binding_not_found",
        ComponentViewBindingErrorKind::InstanceNotActive => "component.view_instance_invalid_state",
        ComponentViewBindingErrorKind::ViewUnknown => "component.view_definition_not_found",
        ComponentViewBindingErrorKind::StyleUnavailable => "component.view_style_not_found",
        ComponentViewBindingErrorKind::ContextMismatch => "component.view_access_denied",
        ComponentViewBindingErrorKind::RevisionExhausted => "component.view_revision_exhausted",
        ComponentViewBindingErrorKind::LockPoisoned => "component.view_unavailable",
        ComponentViewBindingErrorKind::InvalidRequest
        | ComponentViewBindingErrorKind::InvalidContext
        | ComponentViewBindingErrorKind::BindingIdCollision
        | ComponentViewBindingErrorKind::InvalidBinding => "component.view_invalid_request",
    }
}

fn component_startup_failure_code(error: &str) -> YichenDiagnosticCode {
    if matches!(
        error,
        "component.embedded_author_manifest_invalid"
            | "component.registry_initialization_failed"
            | "component.dependency_inventory_invalid"
    ) {
        YichenDiagnosticCode::ComponentDiscoveryFailed
    } else {
        YichenDiagnosticCode::ComponentInitializationFailed
    }
}

fn component_activation_reason(desired: bool, registered: bool, dependencies_ready: bool) -> Option<&'static str> {
    if !desired {
        Some("component.disabled_by_user")
    } else if !registered {
        Some("component.registration_disabled")
    } else if !dependencies_ready {
        Some("component.dependencies_unavailable")
    } else {
        None
    }
}

fn initialize_system_catalogs(
    author_manifests: Vec<ComponentAuthorManifest>,
) -> Result<(ComponentAuthorCatalog, ComponentRegistry), &'static str> {
    for author in &author_manifests {
        yichen_standard_tools::validate_standard_tool_feature_declarations(
            &author.content.tool_requirements,
        )
        .map_err(|_| "component.standard_tool_features_invalid")?;
    }
    let mut authors = ComponentAuthorCatalog::default();
    authors
        .replace_all(author_manifests.clone())
        .map_err(|_| "component.author_catalog_initialization_failed")?;

    let candidates = author_manifests
        .iter()
        .map(compile_author_manifest)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "component.author_manifest_compilation_failed")?
        .into_iter()
        .map(system_candidate)
        .collect::<Vec<_>>();

    let mut registry = ComponentRegistry::default();
    registry
        .replace_all(candidates)
        .map_err(|_| "component.registry_initialization_failed")?;
    Ok((authors, registry))
}

fn system_candidate(
    manifest: yichen_contracts::ComponentManifest,
) -> ComponentRegistrationCandidate {
    let provider_id = manifest.provider_id.clone();
    ComponentRegistrationCandidate {
        manifest,
        source: ComponentRegistrationSource::SystemRelease {
            release_id: "yichen-v0-2".to_owned(),
            provider_id,
        },
        enabled: true,
    }
}

fn validate_author_status(
    manifest: &ComponentAuthorManifest,
    status: &InstanceStatusDraft,
) -> Result<(), &'static str> {
    validate_author_component_status(manifest, status).map_err(|error| match error.kind() {
        ComponentStatusProjectionErrorKind::InvalidManifest => "component.author_manifest_invalid",
        ComponentStatusProjectionErrorKind::InvalidStatus => {
            "component.instance_status_request_invalid"
        }
        ComponentStatusProjectionErrorKind::SafeFieldNamespaceInvalid => {
            "component.instance_status_field_namespace_invalid"
        }
        ComponentStatusProjectionErrorKind::ReservedSafeField => {
            "component.instance_status_field_reserved"
        }
        ComponentStatusProjectionErrorKind::SafeFieldNotDeclared => {
            "component.instance_status_field_not_declared"
        }
        ComponentStatusProjectionErrorKind::SafeFieldMissing => {
            "component.instance_status_field_missing"
        }
        ComponentStatusProjectionErrorKind::StatusSchemaInvalid => {
            "component.instance_status_schema_invalid"
        }
        ComponentStatusProjectionErrorKind::StatusSchemaMismatch => {
            "component.instance_status_schema_mismatch"
        }
        ComponentStatusProjectionErrorKind::StatusTooLarge => "component.instance_status_too_large",
        ComponentStatusProjectionErrorKind::SerializationFailed => {
            "component.instance_status_serialization_failed"
        }
        ComponentStatusProjectionErrorKind::OwnerMismatch
        | ComponentStatusProjectionErrorKind::StatusInstanceMismatch => {
            "component.instance_status_owner_invalid"
        }
    })
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<yichen_contracts::TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn require_authenticated(authenticated: bool) -> Result<(), &'static str> {
    if authenticated {
        Ok(())
    } else {
        Err("identity.authentication_required")
    }
}

#[cfg(test)]
#[path = "component_host_retirement_tests.rs"]
mod retirement_tests;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use yichen_components::system_journal_author_manifest;
    use yichen_contracts::{
        COMPONENT_CONTENT_CONTRACT_VERSION, COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
        CommandOutcome, ComponentCatalogRequest, ComponentContentDocument, ComponentContentPatch,
        ComponentContentPatchEnvelope, ComponentInstanceRecord, InstanceSafeField,
        InstanceSafeFieldValue, TraceContext,
    };

    use super::*;
    use crate::annotation_store::{
        ANNOTATION_LIST_COMMAND, ANNOTATION_UPSERT_COMMAND, AnnotationMutationRequest,
        AnnotationScopeRequest, DesktopAnnotationStoreState,
    };

    static NEXT_PERSISTENT_FIXTURE: AtomicU64 = AtomicU64::new(1);

    struct PersistentHostFixture {
        root: PathBuf,
        identities: PathBuf,
        logs: PathBuf,
    }

    impl PersistentHostFixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-component-host-{}-{}",
                std::process::id(),
                NEXT_PERSISTENT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
            let identities = root.join("identities");
            let logs = root.join("logs");
            fs::create_dir_all(&identities).expect("identity fixture");
            fs::create_dir_all(&logs).expect("logs fixture");
            Self {
                root,
                identities,
                logs,
            }
        }

        fn host(&self) -> DesktopComponentState {
            DesktopComponentState::new_persistent(
                self.identities.clone(),
                DesktopDiagnosticsState::new(&self.logs),
            )
            .expect("persistent component host")
        }

        fn host_with_retired_journal_test_catalog(&self) -> DesktopComponentState {
            with_retired_journal_test_catalog(self.host())
        }

        fn component_directory(&self, person_id: &str) -> PathBuf {
            self.identities.join(person_id).join("components")
        }

        fn diagnostics_file(&self) -> PathBuf {
            self.logs.join("yichen").join("diagnostics-v1.jsonl")
        }
    }

    impl Drop for PersistentHostFixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).expect("persistent fixture cleanup");
        }
    }

    fn persistent_person(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn with_retired_journal_test_catalog(mut host: DesktopComponentState) -> DesktopComponentState {
        // Native-state fixture only; production discovery must not regain this author.
        assert!(host.authors.manifest("yichen.journal").is_none());
        let mut manifests = host.authors.manifests();
        manifests.push(system_journal_author_manifest());
        let (authors, registry) =
            initialize_system_catalogs(manifests).expect("explicit journal test catalog");
        host.authors = authors;
        host.registry = registry;
        host
    }

    fn retired_journal_test_host() -> DesktopComponentState {
        with_retired_journal_test_catalog(DesktopComponentState::new().expect("component host"))
    }

    fn historical_annotation_test_host() -> DesktopComponentState {
        let mut host = DesktopComponentState::new().expect("component host");
        assert!(host.authors.manifest("yichen.reader").is_none());
        // Historical annotation objects keep their original owner namespace.
        // This minimal native-only fixture never restores a production author.
        let author: ComponentAuthorManifest = serde_json::from_value(serde_json::json!({
            "manifest_version": 2,
            "component_id": "yichen.reader",
            "component_version": "0.0.0",
            "display_name": "Historical Annotation Fixture",
            "summary": "Native ownership and annotation lifetime regression fixture.",
            "icon_ref": "icon.book_open",
            "provider_id": "provider.fixture",
            "trust_level": "system",
            "content": {
                "manual_ref": "manual.annotation_fixture",
                "style_scope": ".annotation-fixture",
                "render_targets": [{
                    "render_target_id": "renderer.annotation_fixture",
                    "kind": "host_builtin",
                    "renderer_id": "renderer.annotation_fixture"
                }],
                "surfaces": [{
                    "surface_id": "yichen.reader.surface.annotation_fixture",
                    "host_kinds": ["window"],
                    "render_target_id": "renderer.annotation_fixture",
                    "tool_feature_slices": ["annotation.cas", "annotation.records"],
                    "visible_fields": [],
                    "submit_commands": [],
                    "activity_projection": ["instance"]
                }],
                "tool_requirements": [{
                    "package_id": "yichen.annotation_store",
                    "version_requirement": "^0.1",
                    "requirement": "required",
                    "feature_slices": ["annotation.cas", "annotation.records"]
                }],
                "backend_capability_requirements": [],
                "content_tools": []
            },
            "instance_rules": {
                "scope": "person",
                "cardinality": {"kind": "limited", "max_instances": 8},
                "service_mode": "local_only",
                "temporary_identity_allowed": false,
                "instance_persistence": "metadata",
                "content_persistence": "business_store",
                "unsaved_close_policy": "business_owned",
                "background_policy": "suspend_when_unprojected",
                "status_summary": {
                    "schema_version": 1,
                    "schema_ref": "schemas/annotation-fixture-status.json",
                    "max_bytes": 4096,
                    "update_debounce_ms": 300,
                    "fields": ["title"]
                },
                "resource_budget": {
                    "initialization": "lazy", "max_background_tasks": 0,
                    "media_policy": "not_applicable"
                }
            },
            "viewport_styles": {
                "default_style_id": "yichen.reader.style.annotation_fixture",
                "surface_defaults": [{
                    "surface_id": "yichen.reader.surface.annotation_fixture",
                    "host_kind": "window",
                    "style_profile_id": "yichen.reader.style.annotation_fixture"
                }],
                "profiles": [{
                    "style_profile_id": "yichen.reader.style.annotation_fixture",
                    "display_name": "Fixture",
                    "purpose": "Native-only annotation lifetime fixture.",
                    "target_surface_id": "yichen.reader.surface.annotation_fixture",
                    "host_kinds": ["window"],
                    "information_fields": [],
                    "geometry": {
                        "min_width": 320, "min_height": 240,
                        "default_width": 640, "default_height": 480,
                        "max_width": null, "max_height": null, "resizable": true
                    },
                    "information_density": "comfortable",
                    "background_policy": "none",
                    "effect_ids": []
                }]
            }
        }))
        .expect("self-contained annotation author");
        let mut manifests = host.authors.manifests();
        manifests.push(author);
        let (authors, registry) =
            initialize_system_catalogs(manifests).expect("explicit annotation test catalog");
        host.authors = authors;
        host.registry = registry;
        host
    }

    fn trace() -> TraceContext {
        TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("valid trace")
    }

    #[test]
    fn standard_task_binding_uses_only_original_declarations_and_captured_host_facts() {
        let mut author = system_journal_author_manifest();
        author.task_types.clear();
        let instance = ComponentInstanceRecord {
            contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
            instance_id: "original-network-instance".into(),
            component_id: author.component_id.clone(),
            component_version: author.component_version.clone(),
            person_id: "remote-member-person".into(),
            workspace_id: "remote-projection-workspace".into(),
            desktop_session_id: "original-network-session".into(),
            instance_label: None,
            state: ComponentInstanceState::Active,
            revision: 1,
            created_at_unix_ms: 1,
        };
        let catalog = yichen_contracts::ComponentCatalogBinding {
            generation: 1,
            catalog_hash: "a".repeat(64),
        };
        assert_eq!(
            standard_task_binding_for_author(
                &author,
                &catalog,
                "host-principal",
                "host-workspace",
                &instance,
                None
            )
            .unwrap(),
            None
        );
        let declaration = yichen_contracts::StandardTaskTypeDeclaration {
            type_id: format!("{}.answer", author.component_id),
            type_version: 1,
            owner_adapter: crate::component_llm_workbench::COMPONENT_WORKBENCH_TASK_ADAPTER.into(),
            display_name: "Answer".into(),
            actions: vec![yichen_contracts::StandardTaskAction::Cancel],
        };
        author.task_types.push(declaration.clone());
        let binding = standard_task_binding_for_author(
            &author,
            &catalog,
            "host-principal",
            "host-workspace",
            &instance,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(binding.type_id, declaration.type_id);
        assert_eq!(binding.principal_id, "host-principal");
        assert_eq!(binding.workspace_id, "host-workspace");
        assert_eq!(binding.source_id, "host-workspace");
        assert_eq!(binding.instance_id, instance.instance_id);
        assert_eq!(binding.catalog, catalog);
        assert_eq!(
            standard_task_binding_for_author(
                &author,
                &catalog,
                "host-principal",
                "host-workspace",
                &instance,
                Some("yichen.journal.unknown")
            ),
            Err("component.task_type_unknown")
        );
        let mut second = declaration.clone();
        second.type_id = format!("{}.second", author.component_id);
        author.task_types.push(second);
        assert_eq!(
            standard_task_binding_for_author(
                &author,
                &catalog,
                "host-principal",
                "host-workspace",
                &instance,
                None
            ),
            Err("component.task_type_required")
        );
        assert!(
            standard_task_binding_for_author(
                &author,
                &catalog,
                "host-principal",
                "host-workspace",
                &instance,
                Some(&declaration.type_id)
            )
            .unwrap()
            .is_some()
        );
        author.task_types[0]
            .actions
            .push(yichen_contracts::StandardTaskAction::Pause);
        assert_eq!(
            standard_task_binding_for_author(
                &author,
                &catalog,
                "host-principal",
                "host-workspace",
                &instance,
                Some(&declaration.type_id)
            ),
            Err("component.task_adapter_unavailable")
        );
    }

    #[test]
    fn startup_failures_map_to_stable_discovery_or_initialization_codes() {
        assert_eq!(
            component_startup_failure_code("component.registry_initialization_failed"),
            YichenDiagnosticCode::ComponentDiscoveryFailed
        );
        assert_eq!(
            component_startup_failure_code("component.instance_metadata_store_unavailable"),
            YichenDiagnosticCode::ComponentInitializationFailed
        );
    }

    #[test]
    fn signed_out_mutations_reject_before_validation_or_side_effects() {
        let fixture = PersistentHostFixture::new();
        let host = fixture.host();
        assert!(!fixture.diagnostics_file().exists());

        let catalog = host.catalog_snapshot().expect("catalog snapshot");
        let forged_create = CommandEnvelope::new(
            trace(),
            "signed-out-forged-create",
            "component.instance.create.forged",
            ComponentInstanceCreateRequest {
                catalog: catalog.catalog,
                component_id: String::new(),
            },
        )
        .expect("structurally valid forged create envelope");
        assert_eq!(
            host.handle_create(forged_create, None),
            Err("identity.authentication_required".into())
        );

        let invalid_control = CommandEnvelope::new(
            trace(),
            "signed-out-invalid-control",
            COMPONENT_INSTANCE_CONTROL_COMMAND,
            ComponentInstanceControlRequest {
                instance_id: String::new(),
                expected_revision: 0,
                action: ComponentInstanceControlAction::Destroy,
            },
        )
        .expect("structurally valid control envelope");
        assert_eq!(
            host.handle_instance_control(invalid_control, None),
            Err("identity.authentication_required")
        );

        let invalid_metadata = CommandEnvelope::new(
            trace(),
            "signed-out-invalid-metadata",
            COMPONENT_INSTANCE_METADATA_UPDATE_COMMAND,
            ComponentInstanceMetadataUpdateRequest {
                instance_id: String::new(),
                expected_revision: 0,
                instance_label: Some("forged".to_owned()),
            },
        )
        .expect("structurally valid metadata envelope");
        assert_eq!(
            host.handle_instance_metadata_update(invalid_metadata, None),
            Err("identity.authentication_required")
        );

        assert!(host.instances.list().expect("instance list").is_empty());
        assert!(
            fs::read_dir(&fixture.identities)
                .expect("identity directory")
                .next()
                .is_none()
        );
        assert!(!fixture.diagnostics_file().exists());
    }

    pub(super) fn create_instance(
        host: &DesktopComponentState,
        component_id: &str,
    ) -> ComponentInstanceRecord {
        create_instance_for(host, component_id, "person-01")
    }

    #[test]
    fn component_activation_blocks_real_create_and_view_after_restart_without_losing_instances() {
        let fixture = PersistentHostFixture::new();
        let person = persistent_person('a');
        let other_person = persistent_person('b');
        let component = "yichen.inspiration_generator";
        let host = fixture.host();
        let instance = create_instance_for(&host, component, &person);
        let scope = || Some((person.clone(), "workspace-01".to_owned()));
        let catalog = host.catalog_snapshot().unwrap();
        let view = catalog.components.iter().find(|item| item.component_id == component).unwrap();
        let open = || CommandEnvelope::new(trace(), "command-activate", COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: instance.instance_id.clone(),
                view_id: view.default_view_id.clone(),
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id: view.default_viewport_style_id.clone(),
                expected_instance_revision: instance.revision,
            }).unwrap();
        host.commands.activation().set(&person, component, 0, false, || Ok(())).unwrap();
        assert_eq!(host.handle_activate(open(), scope()), Err("component.disabled_by_user"));
        let host = fixture.host();
        let create = CommandEnvelope::new(trace(), "command-create", COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest { catalog: catalog.catalog.clone(), component_id: component.to_owned() }).unwrap();
        assert_eq!(host.handle_create(create.clone(), scope()).unwrap_err().code, "component.disabled_by_user");
        assert_eq!(host.handle_activate(open(), scope()), Err("component.disabled_by_user"));
        let visible = host.activation_projection(&person, "workspace-01", catalog.clone()).unwrap();
        let disabled = visible.components.iter().find(|item| item.component_id == component).unwrap();
        assert!(!disabled.desired_enabled && !disabled.effective_enabled);
        assert_eq!(visible.catalog, catalog.catalog);
        assert!(host.handle_create(create, Some((other_person, "workspace-01".to_owned()))).is_ok());
        host.commands.activation().set(&person, component, 1, true, || Ok(())).unwrap();
        host.ensure_person_loaded(&person, "workspace-01").unwrap();
        let mut reopened = open();
        reopened.payload.expected_instance_revision = host.instances.get(&instance.instance_id).unwrap().revision;
        let found = host.handle_activate(reopened, scope()).expect("original instance survives restart and disable");
        let CommandOutcome::Succeeded { data } = found.outcome else { panic!("view should bind") };
        assert_eq!(data.instance_id, instance.instance_id);
    }

    #[test]
    fn component_activation_revokes_unstarted_submit_generation_but_not_original_tool_and_report_scopes() {
        let host = DesktopComponentState::new().unwrap();
        let component = "yichen.inspiration_generator";
        let instance = create_instance(&host, component);
        let capture = |feature| host.capture_standard_tool_scope_for_loan(
            component, &instance.instance_id, "person-01", "workspace-01",
            yichen_standard_tools::LLM_WORKBENCH_PACKAGE_ID, &[feature],
        );
        let submit = capture("llm.task.submit").unwrap();
        let report = capture("llm.task.terminal_report.ack").unwrap();
        assert_eq!(host.with_borrowed_task_submit_scope(&submit, || Ok("dispatch marked")), Ok("dispatch marked"));
        let activation = host.commands.activation();
        activation.set("person-01", component, 0, false, || Ok(())).unwrap();
        assert_eq!(host.with_borrowed_task_submit_scope(&submit, || panic!("new dispatch while disabled")), Err::<(), _>("component.disabled_by_user"));
        assert!(capture("llm.task.submit").is_err());
        assert_eq!(host.with_borrowed_standard_tool_scope(&submit, || Ok("accepted Task callback")), Ok("accepted Task callback"));
        assert_eq!(host.with_borrowed_standard_tool_scope(&report, || Ok("accepted Task ACK")), Ok("accepted Task ACK"));
        activation.set("person-01", component, 1, true, || Ok(())).unwrap();
        assert_eq!(host.with_borrowed_task_submit_scope(&submit, || panic!("old generation resurrected")), Err::<(), _>("component.activation_generation_changed"));
        let fresh = capture("llm.task.submit").unwrap();
        assert_eq!(host.with_borrowed_task_submit_scope(&fresh, || Ok("fresh dispatch")), Ok("fresh dispatch"));
    }

    fn create_instance_for(
        host: &DesktopComponentState,
        component_id: &str,
        person_id: &str,
    ) -> ComponentInstanceRecord {
        let catalog = host.catalog_snapshot().expect("catalog snapshot");
        let request = CommandEnvelope::new(
            trace(),
            format!("create-{component_id}"),
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: catalog.catalog,
                component_id: component_id.to_owned(),
            },
        )
        .expect("create envelope");
        let response = host
            .handle_create(
                request,
                Some((person_id.to_owned(), "workspace-01".to_owned())),
            )
            .expect("create response");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("component instance should be created")
        };
        data.instance.expect("ready instance")
    }

    #[test]
    fn blank_and_builtin_instances_share_label_commit_and_rollback() {
        let fixture = PersistentHostFixture::new();
        let person = persistent_person('a');
        let workspace = "workspace-01";
        let data = crate::component_user_data::DesktopComponentUserDataState::new(fixture.identities.clone()).unwrap();
        let host = fixture.host();
        let blank = host.create_blank(&person, workspace, "941d3509-8b60-45c2-8f87-a7219a1da71f", "Control", &data, || Ok(())).unwrap();
        let mut committed = Vec::new();
        for component_id in [blank.component_id.as_str(), "yichen.inspiration_generator"] {
            let catalog = host.catalog_snapshot_for_scope(&person, workspace).unwrap();
            let create = CommandEnvelope::new(trace(), format!("create-{component_id}"), COMPONENT_INSTANCE_CREATE_COMMAND,
                ComponentInstanceCreateRequest { catalog: catalog.catalog, component_id: component_id.into() }).unwrap();
            let reply = host.handle_create(create, Some((person.clone(), workspace.into()))).unwrap();
            let CommandOutcome::Succeeded {data} = reply.outcome else {panic!("instance create: {component_id}")};
            let created = data.instance.unwrap();
            let saved = update_instance_label(&host, &created, &person, Some("matched control")).unwrap();
            assert_eq!(saved.revision, created.revision + 1);
            host.metadata.as_ref().unwrap().fail_next_write_for_test();
            assert_eq!(update_instance_label(&host, &saved, &person, Some("not committed")), Err("component.metadata_write_failed"));
            committed.push(saved);
        }
        drop(host);
        let restored = list_instances_for(&fixture.host(), &person).unwrap();
        for saved in committed {
            let found = restored.iter().find(|item| item.instance_id == saved.instance_id).unwrap();
            assert_eq!(found.component_id, saved.component_id);
            assert_eq!(found.instance_label.as_deref(), Some("matched control"));
            assert_eq!(found.revision, saved.revision);
        }
    }

    #[test]
    fn component_blank_creates_isolated_durable_declarations_and_binds_only_its_local_page() {
        let fixture = PersistentHostFixture::new();
        let person = persistent_person('a');
        let workspace = "workspace-01";
        let data = crate::component_user_data::DesktopComponentUserDataState::new(fixture.identities.clone()).unwrap();
        let host = fixture.host();
        let first = "39ac3b65-117f-4ccb-87b4-be3c45de506c";
        let second = "29ac3b65-117f-4ccb-87b4-be3c45de506c";
        assert!(host.create_blank(&person,workspace,first,"Name",&data,|| Err::<(),_>("denied")).is_err());
        let a = host.create_blank(&person,workspace,first,"Name",&data,|| Ok(())).unwrap();
        let retry = host.create_blank(&person,workspace,first,"Name",&data,|| Ok(())).unwrap();
        assert_eq!(retry.component_id,a.component_id);
        assert!(host.create_blank(&person,workspace,first,"Different",&data,|| Ok(())).is_err());
        let b = host.create_blank(&person,workspace,second,"Name",&data,|| Ok(())).unwrap();
        assert_ne!(a.component_id,b.component_id);
        assert_ne!(a.data_path,b.data_path);
        assert!(std::path::Path::new(&a.data_path).is_dir());
        let catalog = host.catalog_snapshot_for_scope(&person,workspace).unwrap();
        let summary = catalog.components.iter().find(|s| s.component_id == a.component_id).unwrap();
        assert_eq!(summary.display_name,"Name");
        assert_eq!(summary.service_mode,yichen_contracts::ComponentServiceMode::LocalOnly);
        assert!(crate::workspace_page::personal_page(workspace,catalog.components.clone()).components.iter().any(|c| c.component_id == a.component_id));
        assert!(!crate::workspace_page::trusted_device_page(workspace,"test",catalog.components.clone()).components.iter().any(|c| c.component_id == a.component_id));
        assert!(!serde_json::to_string(&catalog).unwrap().contains("component-user-data"));
        assert!(!host.catalog_snapshot_for_scope(&persistent_person('b'),workspace).unwrap().components.iter().any(|s| s.component_id == a.component_id));
        let scope = || Some((person.clone(), workspace.to_owned()));
        let create = CommandEnvelope::new(trace(),"command-create",COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {catalog:catalog.catalog.clone(),component_id:a.component_id.clone()}).unwrap();
        let CommandOutcome::Succeeded {data:created} = host.handle_create(create,scope()).unwrap().outcome else {panic!("create failed")};
        let id = created.instance.unwrap().instance_id;
        drop(host);
        let host = fixture.host();
        host.ensure_person_loaded(&person,workspace).unwrap();
        let restored = host.instances.get_available(&id).unwrap();
        let open = CommandEnvelope::new(trace(),"command-open",COMPONENT_VIEW_ACTIVATE_COMMAND,ComponentViewActivateRequest {
            instance_id:id,view_id:summary.default_view_id.clone(),logical_desktop_id:"desktop.main".into(),
            viewport_style_id:summary.default_viewport_style_id.clone(),expected_instance_revision:restored.revision
        }).unwrap();
        let CommandOutcome::Succeeded {data:view} = host.handle_activate(open,scope()).unwrap().outcome else {panic!("activation failed")};
        let info = host.blank_info(&person,workspace,&a.component_id,&view.binding_id,view.revision,&data).unwrap();
        assert_eq!(info.data_path,a.data_path);
        assert!(host.blank_info(&person,workspace,&b.component_id,&view.binding_id,view.revision,&data).is_err());
        assert!(host.blank_info(&person,workspace,&a.component_id,&view.binding_id,view.revision+1,&data).is_err());
        assert!(host.blank_info(&person,"other",&a.component_id,&view.binding_id,view.revision,&data).is_err());
    }

    #[test]
    fn standard_tool_scope_requires_instance_ownership_and_declared_features() {
        let host = DesktopComponentState::new().expect("component host");
        let instance = create_instance(&host, "yichen.research_reader");
        assert_eq!(
            host.authorize_standard_tool_scope(
                "yichen.research_reader",
                &instance.instance_id,
                "person-01",
                "yichen.component_user_data",
                &["user_data.read", "user_data.atomic_replace"],
            ),
            Ok(())
        );
        for denied in [
            host.authorize_standard_tool_scope(
                "yichen.research_reader",
                &instance.instance_id,
                "person-02",
                "yichen.component_user_data",
                &["user_data.read"],
            ),
            host.authorize_standard_tool_scope(
                "yichen.inspiration_generator",
                &instance.instance_id,
                "person-01",
                "yichen.component_user_data",
                &["user_data.read"],
            ),
            host.authorize_standard_tool_scope(
                "yichen.research_reader",
                &instance.instance_id,
                "person-01",
                "yichen.component_user_data",
                &["user_data.unknown"],
            ),
        ] {
            assert_eq!(denied, Err("component.standard_tool_scope_denied"));
        }
    }

    #[test]
    fn private_tool_scope_survives_real_suspend_but_never_relaxes_the_normal_gate_or_destroy() {
        let host = DesktopComponentState::new().expect("component host");
        let instance = create_instance(&host, "yichen.research_reader");
        let capture = || {
            host.capture_standard_tool_scope_for_loan(
                "yichen.research_reader",
                &instance.instance_id,
                "person-01",
                "workspace-01",
                "yichen.component_user_data",
                &["user_data.read"],
            )
        };
        let loan = capture().expect("original Active grant");
        for (person, workspace, component, feature) in [
            (
                "person-02",
                "workspace-01",
                "yichen.research_reader",
                "user_data.read",
            ),
            (
                "person-01",
                "workspace-02",
                "yichen.research_reader",
                "user_data.read",
            ),
            (
                "person-01",
                "workspace-01",
                "yichen.inspiration_generator",
                "user_data.read",
            ),
            (
                "person-01",
                "workspace-01",
                "yichen.research_reader",
                "user_data.unknown",
            ),
        ] {
            assert!(
                host.capture_standard_tool_scope_for_loan(
                    component,
                    &instance.instance_id,
                    person,
                    workspace,
                    "yichen.component_user_data",
                    &[feature]
                )
                .is_err()
            );
        }
        let suspended = host
            .handle_instance_control(
                CommandEnvelope::new(
                    trace(),
                    "private-loan-suspend",
                    COMPONENT_INSTANCE_CONTROL_COMMAND,
                    ComponentInstanceControlRequest {
                        instance_id: instance.instance_id.clone(),
                        expected_revision: instance.revision,
                        action: ComponentInstanceControlAction::Suspend,
                    },
                )
                .unwrap(),
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .unwrap();
        let CommandOutcome::Succeeded { data } = suspended.outcome else {
            panic!("real suspension");
        };
        assert_eq!(data.instance.state, ComponentInstanceState::Suspended);
        assert!(capture().is_err(), "Suspend cannot mint a new grant");
        assert!(
            host.authorize_standard_tool_scope(
                "yichen.research_reader",
                &instance.instance_id,
                "person-01",
                "yichen.component_user_data",
                &["user_data.read"]
            )
            .is_err()
        );
        assert_eq!(
            host.with_borrowed_standard_tool_scope(&loan, || Ok("retained original capability")),
            Ok("retained original capability")
        );
        let another_host = DesktopComponentState::new().unwrap();
        assert!(
            another_host
                .with_borrowed_standard_tool_scope(&loan, || Ok(()))
                .is_err()
        );
        host.handle_instance_control(
            CommandEnvelope::new(
                trace(),
                "private-loan-destroy",
                COMPONENT_INSTANCE_CONTROL_COMMAND,
                ComponentInstanceControlRequest {
                    instance_id: instance.instance_id.clone(),
                    expected_revision: data.instance.revision,
                    action: ComponentInstanceControlAction::Destroy,
                },
            )
            .unwrap(),
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
        )
        .unwrap();
        assert!(
            host.with_borrowed_standard_tool_scope(&loan, || Ok(()))
                .is_err()
        );
    }

    #[test]
    fn private_tool_scope_never_adds_delete_to_a_manifest_without_the_original_feature() {
        let mut manifests = embedded_author_manifests().unwrap();
        let author = manifests
            .iter_mut()
            .find(|author| author.component_id == "yichen.research_reader")
            .unwrap();
        for requirement in &mut author.content.tool_requirements {
            requirement
                .feature_slices
                .retain(|feature| feature != "user_data.delete");
            requirement
                .optional_feature_slices
                .retain(|feature| feature != "user_data.delete");
        }
        for surface in &mut author.content.surfaces {
            surface
                .tool_feature_slices
                .retain(|feature| feature != "user_data.delete");
        }
        let (authors, registry) = initialize_system_catalogs(manifests).unwrap();
        let mut host = DesktopComponentState::new().unwrap();
        host.authors = authors;
        host.registry = registry;
        let instance = create_instance(&host, "yichen.research_reader");
        assert!(
            host.capture_standard_tool_scope_for_loan(
                &instance.component_id,
                &instance.instance_id,
                "person-01",
                "workspace-01",
                "yichen.component_user_data",
                &["user_data.read"]
            )
            .is_ok()
        );
        assert!(
            host.capture_standard_tool_scope_for_loan(
                &instance.component_id,
                &instance.instance_id,
                "person-01",
                "workspace-01",
                "yichen.component_user_data",
                &["user_data.read", "user_data.delete"]
            )
            .is_err()
        );
    }

    #[test]
    fn optional_network_declaration_keeps_the_original_local_scope_and_owner_boundary() {
        use yichen_contracts::{ComponentDependencyRequirement, ComponentToolRequirement};
        use yichen_standard_tools::{
            MUSIC_PACKAGE_ID, MUSIC_SLICE_SOURCE_LOCAL, MUSIC_SLICE_SOURCE_NETWORK, MUSIC_VERSION,
        };

        let mut author = embedded_author_manifests()
            .expect("author manifests")
            .into_iter()
            .find(|author| author.component_id == "yichen.research_reader")
            .expect("current built-in author");
        author.content.tool_requirements.push(ComponentToolRequirement {
            package_id: MUSIC_PACKAGE_ID.to_owned(),
            version_requirement: format!("={MUSIC_VERSION}"),
            requirement: ComponentDependencyRequirement::Required,
            feature_slices: vec![MUSIC_SLICE_SOURCE_LOCAL.to_owned()],
            optional_feature_slices: vec![MUSIC_SLICE_SOURCE_NETWORK.to_owned()],
        });
        let host = DesktopComponentState::with_test_local_catalog(vec![author.clone()])
            .expect("isolated component catalog with the standard music declaration");
        let instance = create_instance(&host, &author.component_id);
        for slice in [MUSIC_SLICE_SOURCE_LOCAL, MUSIC_SLICE_SOURCE_NETWORK] {
            assert_eq!(
                host.authorize_standard_tool_scope(
                    &instance.component_id,
                    &instance.instance_id,
                    "person-01",
                    MUSIC_PACKAGE_ID,
                    &[slice]
                ),
                Ok(())
            );
            assert_eq!(
                host.authorize_standard_tool_scope(
                    &instance.component_id,
                    &instance.instance_id,
                    "person-02",
                    MUSIC_PACKAGE_ID,
                    &[slice]
                ),
                Err("component.standard_tool_scope_denied")
            );
        }
        let requirement = author
            .content
            .tool_requirements
            .iter_mut()
            .find(|requirement| requirement.package_id == MUSIC_PACKAGE_ID)
            .expect("fixture music declaration");
        requirement
            .optional_feature_slices
            .push("music.unknown".to_owned());
        assert!(matches!(
            initialize_system_catalogs(vec![author]),
            Err("component.standard_tool_features_invalid")
        ));
    }

    #[test]
    fn destroying_reader_waits_for_writes_and_new_instance_reopens_saved_annotations() {
        let annotation_root = std::env::temp_dir().join(format!(
            "yichen-component-annotation-cleanup-{}-{}",
            std::process::id(),
            NEXT_PERSISTENT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&annotation_root).expect("annotation root");
        let annotation_root = annotation_root
            .canonicalize()
            .expect("canonical annotation root");
        let annotations = Arc::new(
            DesktopAnnotationStoreState::new(annotation_root.clone()).expect("annotation store"),
        );
        let host = Arc::new(historical_annotation_test_host());
        let reader = create_instance(&host, "yichen.reader");
        let object =
            yichen_contracts::NativeMemberComponentProjectionObject::ReaderDocumentSha256 {
                sha256: "a".repeat(64),
            };

        let (write_entered_tx, write_entered_rx) = mpsc::channel();
        let (release_write_tx, release_write_rx) = mpsc::channel();
        let writer_host = Arc::clone(&host);
        let writer_annotations = Arc::clone(&annotations);
        let writer_instance_id = reader.instance_id.clone();
        let writer_object = object.clone();
        let writer = std::thread::spawn(move || {
            let mutation_instance_id = writer_instance_id.clone();
            writer_host.with_authorized_standard_tool_scope(
                "yichen.reader",
                &writer_instance_id,
                "person-01",
                "yichen.annotation_store",
                &["annotation.records", "annotation.cas"],
                || {
                    write_entered_tx.send(()).expect("write entered");
                    release_write_rx.recv().expect("release write");
                    writer_annotations
                        .handle_upsert(
                            CommandEnvelope::new(
                                trace(),
                                "reader-annotation-create",
                                ANNOTATION_UPSERT_COMMAND,
                                AnnotationMutationRequest {
                                    component_id: "yichen.reader".to_owned(),
                                    instance_id: mutation_instance_id,
                                    member_projection: None,
                                    object: Some(writer_object.clone()),
                                    mutation_id: "reader-note-create".to_owned(),
                                    expected_revision: 0,
                                    record_id: "reader-note-01".to_owned(),
                                    record_type: "note".to_owned(),
                                    anchor: serde_json::json!({
                                        "version": 1,
                                        "kind": "section",
                                        "index": 0
                                    }),
                                    body: "saved document note".to_owned(),
                                },
                            )
                            .expect("annotation envelope"),
                            Some("person-01"),
                        )
                        .map(|_| ())
                },
            )
        });
        write_entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("authorized write started");

        let (destroy_tx, destroy_rx) = mpsc::channel();
        let destroy_host = Arc::clone(&host);
        let destroy_instance_id = reader.instance_id.clone();
        let destroy_revision = reader.revision;
        let destroyer = std::thread::spawn(move || {
            let destroy = CommandEnvelope::new(
                trace(),
                "destroy-reader-with-annotations",
                COMPONENT_INSTANCE_CONTROL_COMMAND,
                ComponentInstanceControlRequest {
                    instance_id: destroy_instance_id,
                    expected_revision: destroy_revision,
                    action: ComponentInstanceControlAction::Destroy,
                },
            )
            .expect("destroy envelope");
            destroy_tx
                .send(
                    destroy_host
                        .handle_instance_control(
                            destroy,
                            Some(("person-01".to_owned(), "workspace-01".to_owned())),
                        )
                        .map(|_| ()),
                )
                .expect("destroy result");
        });
        assert!(
            destroy_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "destroy must wait for the authorized annotation mutation"
        );
        release_write_tx.send(()).expect("release annotation write");
        assert_eq!(writer.join().expect("writer join"), Ok(()));
        assert_eq!(destroy_rx.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));
        destroyer.join().expect("destroyer join");

        assert!(
            host.authorize_standard_tool_scope(
                "yichen.reader",
                &reader.instance_id,
                "person-01",
                "yichen.annotation_store",
                &["annotation.records"],
            )
            .is_err()
        );
        let next_reader = create_instance(&host, "yichen.reader");
        assert_ne!(reader.instance_id, next_reader.instance_id);
        let reopened = DesktopAnnotationStoreState::new(annotation_root.clone()).unwrap();
        let listed = host
            .with_authorized_standard_tool_scope(
                "yichen.reader",
                &next_reader.instance_id,
                "person-01",
                "yichen.annotation_store",
                &["annotation.records"],
                || {
                    reopened.handle_list(
                        CommandEnvelope::new(
                            trace(),
                            "reader-annotations-after-destroy",
                            ANNOTATION_LIST_COMMAND,
                            AnnotationScopeRequest {
                                component_id: "yichen.reader".to_owned(),
                                instance_id: next_reader.instance_id.clone(),
                                member_projection: None,
                                object: Some(object.clone()),
                                cursor: None,
                                limit: 20,
                                include_deleted: true,
                            },
                        )
                        .expect("list envelope"),
                        Some("person-01"),
                    )
                },
            )
            .expect("list after destroy");
        let CommandOutcome::Succeeded { data } = listed.outcome else {
            panic!("annotation list should succeed")
        };
        assert_eq!(data.records.len(), 1);
        assert_eq!(data.records[0].body, "saved document note");
        fs::remove_dir_all(annotation_root).expect("annotation cleanup");
    }

    fn list_instances_for(
        host: &DesktopComponentState,
        person_id: &str,
    ) -> Result<Vec<ComponentInstanceRecord>, &'static str> {
        let request = CommandEnvelope::new(
            trace(),
            format!("list-{}", &person_id[..8]),
            COMPONENT_INSTANCE_LIST_COMMAND,
            ComponentInstanceListRequest {},
        )
        .expect("list envelope");
        let response = host.handle_instance_list(
            request,
            Some((person_id.to_owned(), "workspace-01".to_owned())),
        )?;
        let CommandOutcome::Succeeded { data } = response.outcome else {
            return Err("component.instance_list_failed");
        };
        Ok(data.instances)
    }

    fn update_instance_label(
        host: &DesktopComponentState,
        instance: &ComponentInstanceRecord,
        person_id: &str,
        label: Option<&str>,
    ) -> Result<ComponentInstanceRecord, &'static str> {
        let request = CommandEnvelope::new(
            trace(),
            format!("rename-{}", instance.instance_id),
            COMPONENT_INSTANCE_METADATA_UPDATE_COMMAND,
            ComponentInstanceMetadataUpdateRequest {
                instance_id: instance.instance_id.clone(),
                expected_revision: instance.revision,
                instance_label: label.map(str::to_owned),
            },
        )
        .expect("metadata update envelope");
        let response = host.handle_instance_metadata_update(
            request,
            Some((person_id.to_owned(), "workspace-01".to_owned())),
        )?;
        let CommandOutcome::Succeeded { data } = response.outcome else {
            return Err("component.instance_metadata_update_failed");
        };
        Ok(data.instance)
    }

    fn activate_journal(
        host: &DesktopComponentState,
        instance: &ComponentInstanceRecord,
        person_id: &str,
    ) -> ComponentViewBinding {
        let request = CommandEnvelope::new(
            trace(),
            format!("activate-{}", instance.instance_id),
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: instance.instance_id.clone(),
                view_id: "yichen.journal.view.document.window".to_owned(),
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id: "yichen.journal.style.quick_capture".to_owned(),
                expected_instance_revision: instance.revision,
            },
        )
        .expect("activate envelope");
        let response = host
            .handle_activate(
                request,
                Some((person_id.to_owned(), "workspace-01".to_owned())),
            )
            .expect("activate response");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("component view should activate")
        };
        data
    }

    fn journal_status(safe_fields: Vec<InstanceSafeField>) -> InstanceStatusDraft {
        InstanceStatusDraft {
            title: Some("A bounded journal title".to_owned()),
            summary: Some("A bounded status summary without document content.".to_owned()),
            dirty: true,
            current_object_ref: None,
            selection_ref: None,
            safe_fields,
            available_commands: vec!["yichen.journal.content.inspect".to_owned()],
        }
    }

    fn status_publish_request(
        command_id: &str,
        instance_id: &str,
        expected_runtime_revision: u64,
        status: InstanceStatusDraft,
    ) -> CommandEnvelope<ComponentInstanceStatusPublishRequest> {
        CommandEnvelope::new(
            trace(),
            command_id,
            COMPONENT_INSTANCE_STATUS_PUBLISH_COMMAND,
            ComponentInstanceStatusPublishRequest {
                instance_id: instance_id.to_owned(),
                expected_runtime_revision,
                status,
            },
        )
        .expect("status publish envelope")
    }

    fn valid_journal_status() -> InstanceStatusDraft {
        journal_status(vec![
            InstanceSafeField {
                key: "yichen.journal.active_surface_id".to_owned(),
                value: InstanceSafeFieldValue::String("yichen.journal.surface.document".to_owned()),
            },
            InstanceSafeField {
                key: "yichen.journal.document_format".to_owned(),
                value: InstanceSafeFieldValue::String("rich_text".to_owned()),
            },
            InstanceSafeField {
                key: "yichen.journal.has_unsaved_changes".to_owned(),
                value: InstanceSafeFieldValue::Boolean(true),
            },
            InstanceSafeField {
                key: "yichen.journal.word_count".to_owned(),
                value: InstanceSafeFieldValue::Integer(9),
            },
        ])
    }

    #[test]
    fn stale_status_revision_has_a_stable_conflict_and_retry_succeeds_after_get() {
        let host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        let context = Some(("person-01".to_owned(), "workspace-01".to_owned()));
        host.handle_status_publish(
            status_publish_request(
                "status-first",
                &instance.instance_id,
                1,
                valid_journal_status(),
            ),
            context.clone(),
        )
        .expect("first status");
        assert_eq!(
            host.handle_status_publish(
                status_publish_request(
                    "status-stale",
                    &instance.instance_id,
                    1,
                    valid_journal_status(),
                ),
                context.clone(),
            ),
            Err("component.instance_status_revision_conflict")
        );
        let get = CommandEnvelope::new(
            trace(),
            "status-refresh",
            COMPONENT_INSTANCE_STATUS_GET_COMMAND,
            ComponentInstanceStatusGetRequest {
                instance_id: instance.instance_id.clone(),
            },
        )
        .expect("status get envelope");
        let response = host
            .handle_status_get(get, context.clone())
            .expect("status refresh");
        let CommandOutcome::Succeeded { data: refreshed } = response.outcome else {
            panic!("status get should succeed")
        };
        assert_eq!(refreshed.instance.revision, 2);
        host.handle_status_publish(
            status_publish_request(
                "status-retry",
                &instance.instance_id,
                refreshed.instance.revision,
                valid_journal_status(),
            ),
            context,
        )
        .expect("retry after refresh");
    }

    #[test]
    fn content_patch_rejection_command_is_exact_scoped_and_revision_preserving() {
        let host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        let context = Some(("person-01".to_owned(), "workspace-01".to_owned()));
        let publish = CommandEnvelope::new(
            trace(),
            "content-initial",
            COMPONENT_CONTENT_PUBLISH_COMMAND,
            ComponentContentPublishRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: instance.instance_id.clone(),
                expected_revision: 0,
                document: ComponentContentDocument {
                    title: Some("Draft".to_owned()),
                    format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                    text: "hello".to_owned(),
                    rich_document: None,
                },
                applied_patch_ids: Vec::new(),
            },
        )
        .expect("content publish envelope");
        host.handle_content_publish(publish, context.clone())
            .expect("initial content");

        host.content
            .queue_patch(
                ComponentContentPatchEnvelope {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    patch_id: "patch-exact".to_owned(),
                    component_id: "yichen.journal".to_owned(),
                    instance_id: instance.instance_id.clone(),
                    expected_revision: 1,
                    patch: ComponentContentPatch::AppendText {
                        text: " world".to_owned(),
                    },
                },
                "person-01",
                "workspace-01",
            )
            .expect("pending patch");

        let foreign_scope = CommandEnvelope::new(
            trace(),
            "content-reject-foreign",
            COMPONENT_CONTENT_PATCH_REJECT_COMMAND,
            ComponentContentPatchRejectRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: instance.instance_id.clone(),
                expected_revision: 1,
                patch_id: "patch-exact".to_owned(),
                cause: "yichen.journal.content_patch_revision_mismatch".to_owned(),
            },
        )
        .expect("foreign rejection envelope");
        assert_eq!(
            host.handle_content_patch_reject(
                foreign_scope,
                Some(("person-02".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.content_instance_unavailable")
        );

        let stale = CommandEnvelope::new(
            trace(),
            "content-reject-stale",
            COMPONENT_CONTENT_PATCH_REJECT_COMMAND,
            ComponentContentPatchRejectRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: instance.instance_id.clone(),
                expected_revision: 2,
                patch_id: "patch-exact".to_owned(),
                cause: "yichen.journal.content_patch_revision_mismatch".to_owned(),
            },
        )
        .expect("stale rejection envelope");
        assert_eq!(
            host.handle_content_patch_reject(stale, context.clone()),
            Err("component.content_revision_conflict")
        );

        let rejection = CommandEnvelope::new(
            trace(),
            "content-reject-exact",
            COMPONENT_CONTENT_PATCH_REJECT_COMMAND,
            ComponentContentPatchRejectRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: instance.instance_id.clone(),
                expected_revision: 1,
                patch_id: "patch-exact".to_owned(),
                cause: "yichen.journal.content_patch_local_unsynchronized".to_owned(),
            },
        )
        .expect("exact rejection envelope");
        let response = host
            .handle_content_patch_reject(rejection, context.clone())
            .expect("exact rejection");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("content patch rejection should succeed")
        };
        assert_eq!(data.snapshot.expect("snapshot").revision, 1);
        assert!(data.pending_patches.is_empty());

        let data = host
            .content
            .patch_status(
                &yichen_contracts::ComponentContentPatchStatusRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: instance.instance_id,
                    patch_id: "patch-exact".to_owned(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("patch status");
        assert_eq!(
            data.status,
            yichen_contracts::ComponentContentPatchOutcomeStatus::Rejected
        );
        assert_eq!(data.resulting_revision, Some(1));
        assert_eq!(
            data.cause.as_deref(),
            Some("yichen.journal.content_patch_local_unsynchronized")
        );
    }

    #[test]
    fn persistent_instances_restart_with_stable_ids_but_fresh_runtime_payloads() {
        let fixture = PersistentHostFixture::new();
        let person_id = persistent_person('a');
        let instance_id = {
            let host = fixture.host_with_retired_journal_test_catalog();
            let instance = create_instance_for(&host, "yichen.journal", &person_id);
            host.handle_status_publish(
                status_publish_request(
                    "persistent-status",
                    &instance.instance_id,
                    1,
                    journal_status(vec![
                        InstanceSafeField {
                            key: "yichen.journal.active_surface_id".to_owned(),
                            value: InstanceSafeFieldValue::String(
                                "yichen.journal.surface.document".to_owned(),
                            ),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.document_format".to_owned(),
                            value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.has_unsaved_changes".to_owned(),
                            value: InstanceSafeFieldValue::Boolean(true),
                        },
                        InstanceSafeField {
                            key: "yichen.journal.word_count".to_owned(),
                            value: InstanceSafeFieldValue::Integer(9),
                        },
                    ]),
                ),
                Some((person_id.clone(), "workspace-01".to_owned())),
            )
            .expect("publish transient status");
            host.content
                .publish(
                    &ComponentContentPublishRequest {
                        contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                        component_id: "yichen.journal".to_owned(),
                        instance_id: instance.instance_id.clone(),
                        expected_revision: 0,
                        document: ComponentContentDocument {
                            title: Some("Transient draft".to_owned()),
                            format_id: "application/vnd.yichen.rich-document+json;version=1"
                                .to_owned(),
                            text: "must not survive restart".to_owned(),
                            rich_document: None,
                        },
                        applied_patch_ids: Vec::new(),
                    },
                    &person_id,
                    "workspace-01",
                )
                .expect("publish transient content");
            host.commands
                .enqueue(
                    "yichen.journal",
                    "yichen.journal.content.patch",
                    &instance.instance_id,
                    2,
                    serde_json::json!({"patch": "transient"}),
                    &person_id,
                    "workspace-01",
                )
                .expect("queue transient command");
            instance.instance_id
        };

        let host = fixture.host_with_retired_journal_test_catalog();
        let restored = list_instances_for(&host, &person_id).expect("restart list");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].instance_id, instance_id);
        let runtime = host
            .runtime
            .get(&InstanceAccessRequest {
                contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                instance_id: instance_id.clone(),
                person_id: person_id.clone(),
                workspace_id: "workspace-01".to_owned(),
            })
            .expect("fresh runtime entry");
        assert!(runtime.status.is_none());
        let content = host
            .content
            .get(
                &ComponentContentGetRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: instance_id.clone(),
                },
                &person_id,
                "workspace-01",
            )
            .expect("fresh content state");
        assert!(content.snapshot.is_none());
        assert!(content.pending_patches.is_empty());
        let commands = host
            .commands
            .pull(
                &ComponentInstanceCommandPullRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: instance_id.clone(),
                    limit: 8,
                },
                &person_id,
                "workspace-01",
            )
            .expect("fresh command queue");
        assert!(commands.commands.is_empty());

        host.clear_person(&person_id).expect("logout memory clear");
        let after_relogin = list_instances_for(&host, &person_id).expect("relogin list");
        assert_eq!(after_relogin[0].instance_id, instance_id);
    }

    #[test]
    fn metadata_write_failure_rolls_back_create_in_memory_and_on_restart() {
        let fixture = PersistentHostFixture::new();
        let person_id = persistent_person('b');
        let host = fixture.host_with_retired_journal_test_catalog();
        host.metadata
            .as_ref()
            .expect("metadata store")
            .fail_next_write_for_test();
        let catalog = host.catalog_snapshot().expect("catalog snapshot");
        let request = CommandEnvelope::new(
            trace(),
            "create-write-failure",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: catalog.catalog,
                component_id: "yichen.journal".to_owned(),
            },
        )
        .expect("create envelope");
        assert_eq!(
            host.handle_create(
                request,
                Some((person_id.clone(), "workspace-01".to_owned())),
            ),
            Err("component.metadata_write_failed".into())
        );
        assert!(
            list_instances_for(&host, &person_id)
                .expect("same host list")
                .is_empty()
        );
        drop(host);
        assert!(
            list_instances_for(
                &fixture.host_with_retired_journal_test_catalog(),
                &person_id
            )
            .expect("restart list")
            .is_empty()
        );
    }

    #[test]
    fn instance_label_persists_and_refreshes_the_same_binding_title() {
        let fixture = PersistentHostFixture::new();
        let person_id = persistent_person('d');
        let (instance_id, labeled_revision, binding_id) = {
            let host = fixture.host_with_retired_journal_test_catalog();
            let created = create_instance_for(&host, "yichen.journal", &person_id);
            let original_binding = activate_journal(&host, &created, &person_id);
            let labeled = update_instance_label(&host, &created, &person_id, Some("  私人日志  "))
                .expect("rename");
            assert_eq!(labeled.instance_label.as_deref(), Some("私人日志"));
            assert_eq!(labeled.revision, created.revision + 1);
            let rebound = activate_journal(&host, &labeled, &person_id);
            assert_eq!(rebound.binding_id, original_binding.binding_id);
            assert_eq!(rebound.revision, original_binding.revision + 1);
            assert_eq!(rebound.title, "私人日志");
            (labeled.instance_id, labeled.revision, rebound.binding_id)
        };

        let restarted = fixture.host_with_retired_journal_test_catalog();
        let restored = list_instances_for(&restarted, &person_id)
            .expect("restart list")
            .into_iter()
            .find(|instance| instance.instance_id == instance_id)
            .expect("restored instance");
        assert_eq!(restored.revision, labeled_revision);
        assert_eq!(restored.instance_label.as_deref(), Some("私人日志"));
        let restored_binding = activate_journal(&restarted, &restored, &person_id);
        assert_eq!(restored_binding.title, "私人日志");
        assert_ne!(restored_binding.binding_id, binding_id);
    }

    #[test]
    fn metadata_write_failure_rolls_back_instance_label_and_revision() {
        let fixture = PersistentHostFixture::new();
        let person_id = persistent_person('e');
        let host = fixture.host_with_retired_journal_test_catalog();
        let created = create_instance_for(&host, "yichen.journal", &person_id);
        host.metadata
            .as_ref()
            .expect("metadata store")
            .fail_next_write_for_test();
        assert_eq!(
            update_instance_label(&host, &created, &person_id, Some("不会保存")),
            Err("component.metadata_write_failed")
        );
        let current = list_instances_for(&host, &person_id)
            .expect("same host list")
            .into_iter()
            .find(|instance| instance.instance_id == created.instance_id)
            .expect("rolled back instance");
        assert_eq!(current.instance_label, None);
        assert_eq!(current.revision, created.revision);
        drop(host);

        let restored = list_instances_for(
            &fixture.host_with_retired_journal_test_catalog(),
            &person_id,
        )
        .expect("restart list")
        .into_iter()
        .find(|instance| instance.instance_id == created.instance_id)
        .expect("persisted original");
        assert_eq!(restored.instance_label, None);
        assert_eq!(restored.revision, created.revision);
    }

    #[test]
    fn failed_second_runtime_restore_leaves_no_partial_person_state() {
        let fixture = PersistentHostFixture::new();
        let person_id = persistent_person('c');
        let expected_ids = {
            let host = fixture.host_with_retired_journal_test_catalog();
            let first = create_instance_for(&host, "yichen.journal", &person_id);
            let second = create_instance_for(&host, "yichen.journal", &person_id);
            let mut ids = vec![first.instance_id, second.instance_id];
            ids.sort();
            ids
        };
        let host = fixture.host_with_retired_journal_test_catalog();
        host.fail_restore_after_for_test(1);
        assert_eq!(
            list_instances_for(&host, &person_id),
            Err("component.instance_runtime_restore_failed")
        );
        assert!(
            host.instances
                .list()
                .expect("manager after rollback")
                .into_iter()
                .all(|instance| instance.person_id != person_id)
        );
        assert!(
            host.runtime
                .list(&InstanceListRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    person_id: person_id.clone(),
                    workspace_id: None,
                    owner: None,
                    include_destroyed: true,
                })
                .expect("runtime after rollback")
                .is_empty()
        );
        let mut retried_ids = list_instances_for(&host, &person_id)
            .expect("clean retry")
            .into_iter()
            .map(|instance| instance.instance_id)
            .collect::<Vec<_>>();
        retried_ids.sort();
        assert_eq!(retried_ids, expected_ids);
    }

    #[test]
    fn destroy_cleanup_failure_restores_content_commands_runtime_and_metadata() {
        let host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        host.content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: instance.instance_id.clone(),
                    expected_revision: 0,
                    document: ComponentContentDocument {
                        title: Some("Rollback".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text: "restore this body".to_owned(),
                        rich_document: None,
                    },
                    applied_patch_ids: Vec::new(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("content before destroy");
        host.commands
            .enqueue(
                "yichen.journal",
                "yichen.journal.content.patch",
                &instance.instance_id,
                1,
                serde_json::json!({"patch": "restore"}),
                "person-01",
                "workspace-01",
            )
            .expect("command before destroy");
        host.commands.fail_next_clear_for_test();
        let request = CommandEnvelope::new(
            trace(),
            "destroy-cleanup-failure",
            COMPONENT_INSTANCE_CONTROL_COMMAND,
            ComponentInstanceControlRequest {
                instance_id: instance.instance_id.clone(),
                expected_revision: instance.revision,
                action: ComponentInstanceControlAction::Destroy,
            },
        )
        .expect("destroy envelope");
        assert_eq!(
            host.handle_instance_control(
                request,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.instance_destroy_cleanup_failed")
        );
        assert_eq!(
            host.instances
                .get(&instance.instance_id)
                .expect("manager restored")
                .state,
            yichen_contracts::ComponentInstanceState::Active
        );
        assert_eq!(
            host.runtime
                .get(&InstanceAccessRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    instance_id: instance.instance_id.clone(),
                    person_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                })
                .expect("runtime restored")
                .instance
                .lifecycle,
            yichen_contracts::InstanceLifecycle::Active
        );
        let content = host
            .content
            .get(
                &ComponentContentGetRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    instance_id: instance.instance_id.clone(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("content restored");
        assert_eq!(
            content.snapshot.expect("content snapshot").document.text,
            "restore this body"
        );
        let commands = host
            .commands
            .pull(
                &ComponentInstanceCommandPullRequest {
                    contract_version: COMPONENT_INSTANCE_COMMAND_CONTRACT_VERSION,
                    instance_id: instance.instance_id,
                    limit: 8,
                },
                "person-01",
                "workspace-01",
            )
            .expect("commands restored");
        assert_eq!(commands.commands.len(), 1);
    }

    #[test]
    fn retired_reader_is_unavailable_without_reviving_or_deleting_historical_state() {
        let fixture = PersistentHostFixture::new();
        let person = persistent_person('8');
        let host = fixture.host();
        let catalog = host.catalog_snapshot().unwrap();
        assert!(host.authors.manifest("yichen.reader").is_none());
        assert!(
            catalog
                .components
                .iter()
                .all(|component| component.component_id != "yichen.reader")
        );
        let live = ComponentInstancePersistenceRecord {
            record: ComponentInstanceRecord {
                contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
                instance_id: "instance-current-author".to_owned(),
                component_id: "yichen.research_reader".to_owned(),
                component_version: host
                    .authors
                    .manifest("yichen.research_reader")
                    .unwrap()
                    .component_version
                    .clone(),
                person_id: person.clone(),
                workspace_id: "workspace-01".to_owned(),
                desktop_session_id: "desktop-personal".to_owned(),
                instance_label: None,
                state: ComponentInstanceState::Active,
                revision: 1,
                created_at_unix_ms: 1,
            },
            desired_state: ComponentInstanceState::Active,
        };
        let mut historical = live.clone();
        historical.record.instance_id = "instance-retired-reader".to_owned();
        historical.record.component_id = "yichen.reader".to_owned();
        historical.record.component_version = "0.0.0".to_owned();
        host.metadata
            .as_ref()
            .unwrap()
            .save(&person, &[historical.clone(), live.clone()])
            .unwrap();
        let metadata = fixture
            .component_directory(&person)
            .join("instances-v2.json");
        let before = fs::read(&metadata).unwrap();
        let history = fixture
            .component_directory(&person)
            .join("historical-annotations.fixture");
        fs::write(&history, b"retained historical annotation bytes").unwrap();

        let restored = list_instances_for(&host, &person).unwrap();
        assert_eq!(restored, vec![live.record]);
        assert!(host.instances.get(&historical.record.instance_id).is_err());
        assert_eq!(
            host.deferred_metadata_sources.lock().unwrap()[&person][&historical.record.instance_id],
            MetadataSourceDeferral::NotBound,
            "unknown source keeps the existing dormant-metadata policy"
        );
        assert_eq!(
            host.dormant_records.lock().unwrap()[&person],
            vec![historical]
        );
        assert_eq!(fs::read(&metadata).unwrap(), before);
        assert_eq!(
            fs::read(&history).unwrap(),
            b"retained historical annotation bytes"
        );
        assert_eq!(
            host.handle_create(
                CommandEnvelope::new(
                    trace(),
                    "retired-reader-create",
                    COMPONENT_INSTANCE_CREATE_COMMAND,
                    ComponentInstanceCreateRequest {
                        catalog: catalog.catalog,
                        component_id: "yichen.reader".to_owned(),
                    },
                )
                .unwrap(),
                Some((person, "workspace-01".to_owned())),
            ),
            Err("component.instance_create_component_unavailable".into())
        );
    }

    #[test]
    fn durable_diagnostics_keep_schema_failures_separate_from_release_refresh() {
        let fixture = PersistentHostFixture::new();
        let corrupt_person = persistent_person('d');
        let future_person = persistent_person('e');
        let rejected_person = persistent_person('f');
        for person_id in [&corrupt_person, &future_person, &rejected_person] {
            fs::create_dir_all(fixture.component_directory(person_id))
                .expect("component metadata directory");
        }
        fs::write(
            fixture
                .component_directory(&corrupt_person)
                .join("instances-v2.json"),
            b"{broken",
        )
        .expect("corrupt metadata");
        fs::write(
            fixture
                .component_directory(&future_person)
                .join("instances-v2.json"),
            br#"{"schema_version":3,"generation":1}"#,
        )
        .expect("future metadata");
        let host = fixture.host();
        host.metadata
            .as_ref()
            .expect("metadata store")
            .save(
                &rejected_person,
                &[ComponentInstancePersistenceRecord {
                    record: ComponentInstanceRecord {
                        contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
                        instance_id: "instance-rejected-version".to_owned(),
                        component_id: "yichen.research_reader".to_owned(),
                        component_version: "99.0.0".to_owned(),
                        person_id: rejected_person.clone(),
                        workspace_id: "workspace-01".to_owned(),
                        desktop_session_id: "desktop-personal".to_owned(),
                        instance_label: None,
                        state: yichen_contracts::ComponentInstanceState::Active,
                        revision: 1,
                        created_at_unix_ms: 1,
                    },
                    desired_state: yichen_contracts::ComponentInstanceState::Active,
                }],
            )
            .expect("rejected metadata fixture");
        assert!(
            list_instances_for(&host, &corrupt_person)
                .expect("corrupt metadata degrades")
                .is_empty()
        );
        assert!(
            list_instances_for(&host, &future_person)
                .expect("future metadata is protected")
                .is_empty()
        );
        let restored = list_instances_for(&host, &rejected_person)
            .expect("release change retains the instance");
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].instance_id, "instance-rejected-version");
        let current_version = &host
            .authors
            .manifest("yichen.research_reader")
            .unwrap()
            .component_version;
        assert_eq!(&restored[0].component_version, current_version);
        assert_eq!(restored[0].revision, 2);
        let diagnostics =
            fs::read_to_string(fixture.diagnostics_file()).expect("durable component diagnostics");
        assert!(diagnostics.contains("component.metadata_snapshot_invalid"));
        assert!(diagnostics.contains("component.metadata_version_unsupported"));
        assert!(!diagnostics.contains("component_version_mismatch"));
        let preserved = host
            .metadata
            .as_ref()
            .unwrap()
            .load(&rejected_person)
            .unwrap()
            .records;
        assert_eq!(preserved.len(), 1);
        assert_eq!(preserved[0].record.component_id, "yichen.research_reader");
        assert_eq!(&preserved[0].record.component_version, current_version);
        assert_eq!(preserved[0].record.revision, 2);
        assert!(host.deferred_metadata_sources.lock().unwrap()[&rejected_person].is_empty());
    }

    #[test]
    fn host_composes_standard_tools_with_a_backend_owned_journal_instance_and_view() {
        let host = retired_journal_test_host();
        let catalog = host.catalog_snapshot().expect("catalog snapshot");
        let component_ids = catalog
            .components
            .iter()
            .map(|component| component.component_id.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            component_ids,
            vec![
                "yichen.inspiration_generator".to_owned(),
                "yichen.journal".to_owned(),
                "yichen.research_reader".to_owned(),
            ]
        );
        let raw_catalog = host.registry.snapshot().expect("raw catalog");
        assert_ne!(catalog.catalog, raw_catalog.catalog);

        let mut stale_catalog = catalog.catalog.clone();
        stale_catalog.catalog_hash = "a".repeat(64);
        let stale_create = CommandEnvelope::new(
            trace(),
            "component-create-stale",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: stale_catalog,
                component_id: "yichen.journal".to_owned(),
            },
        )
        .expect("stale create envelope");
        assert_eq!(
            host.handle_create(
                stale_create,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.catalog_stale".into())
        );

        let create = CommandEnvelope::new(
            trace(),
            "component-create-01",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: catalog.catalog,
                component_id: "yichen.journal".to_owned(),
            },
        )
        .expect("create envelope");
        let created = host
            .handle_create(
                create,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .expect("create response");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("journal instance should be created")
        };
        let instance = data.instance.expect("backend-owned instance");

        let activate = CommandEnvelope::new(
            trace(),
            "component-activate-01",
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: instance.instance_id.clone(),
                view_id: "yichen.journal.view.document.window".to_owned(),
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id: "yichen.journal.style.quick_capture".to_owned(),
                expected_instance_revision: instance.revision,
            },
        )
        .expect("activate envelope");
        let binding = host
            .handle_activate(
                activate,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .expect("activate response");
        let CommandOutcome::Succeeded { data } = binding.outcome else {
            panic!("journal view should be activated")
        };
        assert_eq!(data.instance_id, instance.instance_id);
        assert_eq!(data.component_id, "yichen.journal");
        assert_eq!(data.view_id, "yichen.journal.view.document.window");
        assert_eq!(data.logical_desktop_id, "desktop.main");
        assert_eq!(data.viewport_style_id, "yichen.journal.style.quick_capture");

        let signed_out_wrong_command = CommandEnvelope::new(
            trace(),
            "component-catalog-signed-out-wrong-command",
            "component.catalog.forged",
            ComponentCatalogRequest {},
        )
        .expect("well-formed forged catalog envelope");
        assert_eq!(
            host.handle_catalog(signed_out_wrong_command, false),
            Err("identity.authentication_required")
        );

        let locked_catalog = CommandEnvelope::new(
            trace(),
            "component-catalog-locked",
            COMPONENT_CATALOG_COMMAND,
            ComponentCatalogRequest {},
        )
        .expect("catalog envelope");
        assert_eq!(
            host.handle_catalog(locked_catalog, false),
            Err("identity.authentication_required")
        );
    }

    #[test]
    fn every_build_discovered_author_component_is_registered_by_the_desktop() {
        let host = DesktopComponentState::new().expect("component host");
        let catalog = host.catalog_snapshot().expect("catalog snapshot");
        let registered = catalog
            .components
            .iter()
            .map(|component| component.component_id.as_str())
            .collect::<Vec<_>>();
        for manifest in embedded_author_manifests().expect("embedded author manifests") {
            assert!(registered.contains(&manifest.component_id.as_str()));
        }
    }

    #[test]
    fn author_status_publish_enforces_component_field_namespace_and_allowlist() {
        let host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        let context = Some(("person-01".to_owned(), "workspace-01".to_owned()));

        let external = status_publish_request(
            "status-external-prefix",
            &instance.instance_id,
            1,
            journal_status(vec![InstanceSafeField {
                key: "other.component.word_count".to_owned(),
                value: InstanceSafeFieldValue::Integer(12),
            }]),
        );
        assert_eq!(
            host.handle_status_publish(external, context.clone()),
            Err("component.instance_status_field_namespace_invalid")
        );

        let undeclared = status_publish_request(
            "status-undeclared-field",
            &instance.instance_id,
            1,
            journal_status(vec![InstanceSafeField {
                key: "yichen.journal.page_count".to_owned(),
                value: InstanceSafeFieldValue::Integer(1),
            }]),
        );
        assert_eq!(
            host.handle_status_publish(undeclared, context.clone()),
            Err("component.instance_status_field_not_declared")
        );

        let reserved = status_publish_request(
            "status-reserved-field",
            &instance.instance_id,
            1,
            journal_status(vec![InstanceSafeField {
                key: "yichen.journal.draft_presence".to_owned(),
                value: InstanceSafeFieldValue::Boolean(true),
            }]),
        );
        assert_eq!(
            host.handle_status_publish(reserved, context.clone()),
            Err("component.instance_status_field_reserved")
        );

        let missing = status_publish_request(
            "status-missing-field",
            &instance.instance_id,
            1,
            journal_status(vec![
                InstanceSafeField {
                    key: "yichen.journal.active_surface_id".to_owned(),
                    value: InstanceSafeFieldValue::String(
                        "yichen.journal.surface.document".to_owned(),
                    ),
                },
                InstanceSafeField {
                    key: "yichen.journal.document_format".to_owned(),
                    value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                },
                InstanceSafeField {
                    key: "yichen.journal.has_unsaved_changes".to_owned(),
                    value: InstanceSafeFieldValue::Boolean(true),
                },
            ]),
        );
        assert_eq!(
            host.handle_status_publish(missing, context.clone()),
            Err("component.instance_status_field_missing")
        );

        let schema_mismatch = status_publish_request(
            "status-schema-mismatch",
            &instance.instance_id,
            1,
            journal_status(vec![
                InstanceSafeField {
                    key: "yichen.journal.active_surface_id".to_owned(),
                    value: InstanceSafeFieldValue::String(
                        "yichen.journal.surface.document".to_owned(),
                    ),
                },
                InstanceSafeField {
                    key: "yichen.journal.document_format".to_owned(),
                    value: InstanceSafeFieldValue::String("odt".to_owned()),
                },
                InstanceSafeField {
                    key: "yichen.journal.has_unsaved_changes".to_owned(),
                    value: InstanceSafeFieldValue::Boolean(true),
                },
                InstanceSafeField {
                    key: "yichen.journal.word_count".to_owned(),
                    value: InstanceSafeFieldValue::Integer(12),
                },
            ]),
        );
        assert_eq!(
            host.handle_status_publish(schema_mismatch, context.clone()),
            Err("component.instance_status_schema_mismatch")
        );

        let accepted = status_publish_request(
            "status-accepted",
            &instance.instance_id,
            1,
            journal_status(vec![
                InstanceSafeField {
                    key: "yichen.journal.active_surface_id".to_owned(),
                    value: InstanceSafeFieldValue::String(
                        "yichen.journal.surface.document".to_owned(),
                    ),
                },
                InstanceSafeField {
                    key: "yichen.journal.document_format".to_owned(),
                    value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                },
                InstanceSafeField {
                    key: "yichen.journal.has_unsaved_changes".to_owned(),
                    value: InstanceSafeFieldValue::Boolean(true),
                },
                InstanceSafeField {
                    key: "yichen.journal.word_count".to_owned(),
                    value: InstanceSafeFieldValue::Integer(12),
                },
            ]),
        );
        let response = host
            .handle_status_publish(accepted, context)
            .expect("declared journal status");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("valid status should be published")
        };
        assert_eq!(data.status.expect("status snapshot").revision, 2);
    }

    #[test]
    fn clear_person_removes_every_runtime_layer_without_affecting_other_people() {
        let host = retired_journal_test_host();
        let first = create_instance_for(&host, "yichen.journal", "person-01");
        let second = create_instance_for(&host, "yichen.journal", "person-02");
        let status = status_publish_request(
            "status-before-clear",
            &first.instance_id,
            1,
            journal_status(vec![
                InstanceSafeField {
                    key: "yichen.journal.active_surface_id".to_owned(),
                    value: InstanceSafeFieldValue::String(
                        "yichen.journal.surface.document".to_owned(),
                    ),
                },
                InstanceSafeField {
                    key: "yichen.journal.document_format".to_owned(),
                    value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                },
                InstanceSafeField {
                    key: "yichen.journal.has_unsaved_changes".to_owned(),
                    value: InstanceSafeFieldValue::Boolean(true),
                },
                InstanceSafeField {
                    key: "yichen.journal.word_count".to_owned(),
                    value: InstanceSafeFieldValue::Integer(12),
                },
            ]),
        );
        host.handle_status_publish(
            status,
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
        )
        .expect("status before clear");
        host.content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: first.instance_id.clone(),
                    expected_revision: 0,
                    document: ComponentContentDocument {
                        title: Some("Unsaved".to_owned()),
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text: "Unsaved body".to_owned(),
                        rich_document: None,
                    },
                    applied_patch_ids: Vec::new(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("content before clear");
        let activate = CommandEnvelope::new(
            trace(),
            "activate-before-clear",
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: first.instance_id.clone(),
                view_id: "yichen.journal.view.document.window".to_owned(),
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id: "yichen.journal.style.quick_capture".to_owned(),
                expected_instance_revision: first.revision,
            },
        )
        .expect("activate envelope");
        host.handle_activate(
            activate,
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
        )
        .expect("binding before clear");

        host.clear_person("person-01").expect("clear first person");

        assert_eq!(
            host.instances
                .list()
                .expect("remaining metadata")
                .into_iter()
                .map(|record| record.instance_id)
                .collect::<Vec<_>>(),
            vec![second.instance_id.clone()]
        );
        assert!(
            host.bindings
                .list_active("desktop-personal")
                .expect("remaining bindings")
                .is_empty()
        );
        assert!(
            host.runtime
                .get(&InstanceAccessRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    instance_id: second.instance_id,
                    person_id: "person-02".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                })
                .is_ok()
        );
        let status_get = CommandEnvelope::new(
            trace(),
            "status-after-clear",
            COMPONENT_INSTANCE_STATUS_GET_COMMAND,
            ComponentInstanceStatusGetRequest {
                instance_id: first.instance_id.clone(),
            },
        )
        .expect("status get envelope");
        assert_eq!(
            host.handle_status_get(
                status_get,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.instance_status_not_found")
        );
        let content_get = CommandEnvelope::new(
            trace(),
            "content-after-clear",
            COMPONENT_CONTENT_GET_COMMAND,
            ComponentContentGetRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                instance_id: first.instance_id,
            },
        )
        .expect("content get envelope");
        assert!(
            host.handle_content_get(
                content_get,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .is_err()
        );

        let recreated = create_instance_for(&host, "yichen.journal", "person-01");
        let activate = CommandEnvelope::new(
            trace(),
            "activate-after-clear",
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: recreated.instance_id.clone(),
                view_id: "yichen.journal.view.document.window".to_owned(),
                logical_desktop_id: "desktop.main".to_owned(),
                viewport_style_id: "yichen.journal.style.quick_capture".to_owned(),
                expected_instance_revision: recreated.revision,
            },
        )
        .expect("reactivate envelope");
        let activated = host
            .handle_activate(
                activate,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .expect("reactivated binding");
        let CommandOutcome::Succeeded { data: binding } = activated.outcome else {
            panic!("binding should be active")
        };
        let release = CommandEnvelope::new(
            trace(),
            "release-after-clear",
            COMPONENT_VIEW_RELEASE_COMMAND,
            ComponentViewReleaseRequest {
                binding_id: binding.binding_id,
                expected_binding_revision: binding.revision,
            },
        )
        .expect("release envelope");
        host.handle_release(
            release,
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
        )
        .expect("release after clear");
    }

    #[test]
    fn clear_failure_is_reported_after_fail_closed_best_effort_teardown() {
        let host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        activate_journal(&host, &instance, "person-01");
        host.content
            .publish(
                &ComponentContentPublishRequest {
                    contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                    component_id: "yichen.journal".to_owned(),
                    instance_id: instance.instance_id.clone(),
                    expected_revision: 0,
                    document: ComponentContentDocument {
                        title: None,
                        format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
                        text: "sensitive draft".to_owned(),
                        rich_document: None,
                    },
                    applied_patch_ids: Vec::new(),
                },
                "person-01",
                "workspace-01",
            )
            .expect("content before clear");
        host.commands
            .enqueue(
                "yichen.journal",
                "yichen.journal.content.inspect",
                &instance.instance_id,
                1,
                serde_json::json!({"kind": "inspect"}),
                "person-01",
                "workspace-01",
            )
            .expect("command before clear");
        host.commands.fail_next_clear_for_test();

        assert_eq!(
            host.clear_person("person-01"),
            Err("component.instance_command_clear_failed")
        );
        assert!(host.instances.list().expect("instances").is_empty());
        assert!(
            host.bindings
                .list_active("desktop-personal")
                .expect("bindings")
                .is_empty()
        );
        assert!(
            host.runtime
                .get(&InstanceAccessRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    instance_id: instance.instance_id.clone(),
                    person_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                })
                .is_err()
        );
        assert!(
            host.content
                .get(
                    &ComponentContentGetRequest {
                        contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                        instance_id: instance.instance_id,
                    },
                    "person-01",
                    "workspace-01",
                )
                .is_err()
        );
    }

    #[test]
    fn clear_waits_for_in_flight_reads_without_serializing_other_reads() {
        let host = Arc::new(retired_journal_test_host());
        create_instance(&host, "yichen.journal");
        let held_read = host.component_operation.read().expect("read gate");
        let (read_tx, read_rx) = mpsc::channel();
        let reader = Arc::clone(&host);
        std::thread::spawn(move || {
            read_tx
                .send(list_instances_for(&reader, "person-01").map(|items| items.len()))
                .expect("read result");
        });
        assert_eq!(
            read_rx.recv_timeout(Duration::from_secs(1)),
            Ok(Ok(1)),
            "read guards must remain concurrent"
        );

        let (clear_tx, clear_rx) = mpsc::channel();
        let clearing = Arc::clone(&host);
        std::thread::spawn(move || {
            clear_tx
                .send(clearing.clear_person("person-01"))
                .expect("clear result");
        });
        assert!(clear_rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(held_read);
        assert_eq!(clear_rx.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));
    }

    #[test]
    fn binding_release_and_diagnostic_lookup_are_owner_scoped() {
        let host = retired_journal_test_host();
        let first = create_instance_for(&host, "yichen.journal", "person-01");
        create_instance_for(&host, "yichen.journal", "person-02");
        let binding = activate_journal(&host, &first, "person-01");
        let release = |command_id: &str| {
            CommandEnvelope::new(
                trace(),
                command_id,
                COMPONENT_VIEW_RELEASE_COMMAND,
                ComponentViewReleaseRequest {
                    binding_id: binding.binding_id.clone(),
                    expected_binding_revision: binding.revision,
                },
            )
            .expect("release envelope")
        };

        assert_eq!(
            host.handle_release(
                release("cross-owner-release"),
                Some(("person-02".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.view_access_denied")
        );
        assert_eq!(
            host.handle_release(
                release("cross-workspace-release"),
                Some(("person-01".to_owned(), "workspace-02".to_owned())),
            ),
            Err("component.view_access_denied")
        );
        assert_eq!(
            host.diagnostic_component_for_instance(&first.instance_id, "person-02", "workspace-01"),
            None
        );
        assert_eq!(
            host.diagnostic_context_for_binding(&binding.binding_id, "person-02", "workspace-01"),
            None
        );
        assert_eq!(
            host.diagnostic_context_for_binding(&binding.binding_id, "person-01", "workspace-02"),
            None
        );
        assert_eq!(
            host.diagnostic_context_for_binding(&binding.binding_id, "person-01", "workspace-01"),
            Some(("yichen.journal".to_owned(), first.instance_id))
        );
        assert_eq!(
            host.bindings
                .list_active("desktop-personal")
                .expect("binding retained")
                .len(),
            1
        );
        host.handle_release(
            release("owner-release"),
            Some(("person-01".to_owned(), "workspace-01".to_owned())),
        )
        .expect("owner releases");
    }

    #[test]
    fn singleton_author_create_registration_failure_does_not_remove_reused_runtime() {
        let mut manifest = system_journal_author_manifest();
        manifest.instance_rules.cardinality = ComponentInstancePolicy::Singleton;
        let (authors, registry) =
            initialize_system_catalogs(vec![manifest]).expect("test author catalog");
        let runtime = InstanceRuntime::default();
        let host = DesktopComponentState {
            remote_instances: DesktopComponentState::new()
                .expect("remote fixture")
                .remote_instance_service(),
            authors,
            registry,
            sources: DesktopComponentSourceState::default(),
            instances: ComponentInstanceManager::default(),
            runtime: runtime.clone(),
            content: ComponentContentService::new(
                runtime.clone(),
                ComponentContentStore::default(),
            ),
            commands: ComponentInstanceCommandService::new(runtime),
            inspiration: crate::inspiration_owner::DesktopInspirationOwner::default(),
            bindings: ComponentViewBindingManager::default(),
            dependencies: ComponentDependencyInventory::try_new(standard_component_dependencies())
                .expect("standard dependencies"),
            metadata: None,
            diagnostics: None,
            loaded_scopes: Mutex::new(BTreeMap::new()),
            dormant_records: Mutex::new(BTreeMap::new()),
            deferred_metadata_sources: Mutex::new(BTreeMap::new()),
            private_tool_scope_owner: Arc::new(()),
            instance_retirement_sink: OnceLock::new(),
            component_operation: RwLock::new(()),
            metadata_operation: Mutex::new(()),
            restore_fail_after: Mutex::new(None),
            blank_projection: Mutex::new(None),
        };
        let catalog = host.catalog_snapshot().expect("catalog");
        let component_id = catalog
            .components
            .iter()
            .find(|component| component.instance_policy == ComponentInstancePolicy::Singleton)
            .expect("singleton component")
            .component_id
            .clone();
        let instance = create_instance(&host, &component_id);
        let access = InstanceAccessRequest {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: instance.instance_id.clone(),
            person_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
        };
        let before = host.runtime.get(&access).expect("runtime before retry");
        host.commands.fail_next_allow_for_test();
        let request = CommandEnvelope::new(
            trace(),
            "singleton-reuse-failure",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: catalog.catalog,
                component_id,
            },
        )
        .expect("create envelope");
        assert_eq!(
            host.handle_create(
                request,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.instance_command_registration_failed".into())
        );
        assert_eq!(host.runtime.get(&access).expect("runtime retained"), before);
    }

    #[test]
    fn create_and_status_errors_keep_stable_kinds() {
        assert_eq!(
            map_instance_create_error(ComponentInstanceManagerErrorKind::InstanceLimitReached),
            "component.instance_create_capacity_reached"
        );
        assert_eq!(
            map_instance_create_error(ComponentInstanceManagerErrorKind::ComponentDisabled),
            "component.instance_create_component_disabled"
        );
        assert_eq!(
            map_status_get_runtime_error(InstanceRuntimeErrorKind::InstanceUnknown),
            "component.instance_status_not_found"
        );
        assert_eq!(
            map_status_get_runtime_error(InstanceRuntimeErrorKind::AccessDenied),
            "component.instance_status_access_denied"
        );
    }

    #[test]
    fn dormant_records_obey_current_policy_terminal_filter_and_person_cardinality() {
        let mut host = retired_journal_test_host();
        let person_id = "person-01";
        let instance = create_instance(&host, "yichen.journal");
        let oldest = host
            .instances
            .persistence_records_for_person(person_id)
            .expect("metadata")
            .into_iter()
            .find(|record| record.record.instance_id == instance.instance_id)
            .expect("journal record");
        let mut newer = oldest.clone();
        newer.record.instance_id = "instance-dormant-newer".to_owned();
        newer.record.workspace_id = "workspace-02".to_owned();
        newer.record.created_at_unix_ms = oldest.record.created_at_unix_ms + 1;
        let mut terminal = newer.clone();
        terminal.record.instance_id = "instance-dormant-terminal".to_owned();
        terminal.record.state = ComponentInstanceState::PendingDestroy;
        terminal.record.created_at_unix_ms += 1;
        let mut manifest = system_journal_author_manifest();
        manifest.instance_rules.scope = ComponentInstanceScope::Person;
        manifest.instance_rules.cardinality = ComponentInstancePolicy::Limited { max_instances: 1 };
        host.authors
            .replace_all(vec![manifest.clone()])
            .expect("policy override");

        let normalized = host
            .normalize_persistable_records(person_id, vec![newer, terminal, oldest.clone()])
            .expect("normalize");
        assert_eq!(normalized.records, vec![oldest]);
        assert!(normalized.rejected.iter().any(|rejection| {
            rejection.cause_code == "component.metadata_rejection.instance_limit_reached"
        }));
        assert!(normalized.rejected.iter().any(|rejection| {
            rejection.cause_code == "component.metadata_rejection.terminal_lifecycle"
        }));

        manifest.instance_rules.instance_persistence = ComponentInstancePersistence::None;
        host.authors
            .replace_all(vec![manifest])
            .expect("persistence policy override");
        let normalized = host
            .normalize_persistable_records(person_id, normalized.records)
            .expect("normalize changed policy");
        assert!(normalized.records.is_empty());
        assert_eq!(
            normalized.rejected[0].cause_code,
            "component.metadata_rejection.persistence_policy"
        );
    }

    #[test]
    fn dormant_multi_scope_limit_rejects_create_before_runtime_mutation() {
        let mut host = DesktopComponentState::new().expect("component host");
        let mut manifest = system_journal_author_manifest();
        manifest.instance_rules.scope = ComponentInstanceScope::Person;
        manifest.instance_rules.cardinality = ComponentInstancePolicy::Multi;
        let component_version = manifest.component_version.clone();
        let (authors, registry) =
            initialize_system_catalogs(vec![manifest]).expect("multi policy override");
        host.authors = authors;
        host.registry = registry;
        let person_id = "person-01";
        let records = (0..COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE)
            .map(|index| ComponentInstancePersistenceRecord {
                record: ComponentInstanceRecord {
                    contract_version: yichen_contracts::COMPONENT_INSTANCE_CONTRACT_VERSION,
                    instance_id: format!("instance-dormant-{index:03}"),
                    component_id: "yichen.journal".to_owned(),
                    component_version: component_version.clone(),
                    person_id: person_id.to_owned(),
                    workspace_id: format!("workspace-{index:03}"),
                    desktop_session_id: "desktop-personal".to_owned(),
                    instance_label: None,
                    state: ComponentInstanceState::Active,
                    revision: 1,
                    created_at_unix_ms: index as u64 + 1,
                },
                desired_state: ComponentInstanceState::Active,
            })
            .collect();
        host.dormant_records
            .lock()
            .expect("dormant state")
            .insert(person_id.to_owned(), records);
        let catalog = host.catalog_snapshot().expect("catalog");
        let request = CommandEnvelope::new(
            trace(),
            "dormant-multi-capacity",
            COMPONENT_INSTANCE_CREATE_COMMAND,
            ComponentInstanceCreateRequest {
                catalog: catalog.catalog,
                component_id: "yichen.journal".to_owned(),
            },
        )
        .expect("create envelope");

        assert_eq!(
            host.handle_create(
                request,
                Some((person_id.to_owned(), "workspace-current".to_owned())),
            ),
            Err(ComponentInstanceCreateFailure::capacity(
                COMPONENT_MULTI_INSTANCE_LIMIT_PER_SCOPE
            ))
        );
        assert!(host.instances.list().expect("instances").is_empty());
        assert!(
            host.runtime
                .list(&InstanceListRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    person_id: person_id.to_owned(),
                    workspace_id: None,
                    owner: None,
                    include_destroyed: true,
                })
                .expect("runtime")
                .is_empty()
        );
    }

    #[test]
    fn suspend_reconcile_revision_exhaustion_rolls_back_every_host_layer() {
        let host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        let original = activate_journal(&host, &instance, "person-01");
        let mut released = host
            .bindings
            .remove_instances(std::slice::from_ref(&instance.instance_id))
            .expect("prepare high revision");
        released[0].revision = u64::MAX;
        host.bindings
            .restore_released_for_rollback(&released)
            .expect("restore max-minus-one binding");
        let alternate_style = host
            .catalog_snapshot()
            .expect("catalog")
            .components
            .into_iter()
            .find(|component| component.component_id == "yichen.journal")
            .expect("journal")
            .viewport_styles
            .into_iter()
            .find(|style| {
                style.viewport_style_id != original.viewport_style_id
                    && style.supported_view_ids.contains(&original.view_id)
            })
            .expect("alternate style");
        let activate = CommandEnvelope::new(
            trace(),
            "activate-max-binding",
            COMPONENT_VIEW_ACTIVATE_COMMAND,
            ComponentViewActivateRequest {
                instance_id: instance.instance_id.clone(),
                view_id: original.view_id,
                logical_desktop_id: original.logical_desktop_id,
                viewport_style_id: alternate_style.viewport_style_id,
                expected_instance_revision: instance.revision,
            },
        )
        .expect("activate envelope");
        let response = host
            .handle_activate(
                activate,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            )
            .expect("activate max binding");
        let CommandOutcome::Succeeded { data: max_binding } = response.outcome else {
            panic!("binding should activate")
        };
        assert_eq!(max_binding.revision, u64::MAX);
        let control = CommandEnvelope::new(
            trace(),
            "suspend-max-binding",
            COMPONENT_INSTANCE_CONTROL_COMMAND,
            ComponentInstanceControlRequest {
                instance_id: instance.instance_id.clone(),
                expected_revision: instance.revision,
                action: ComponentInstanceControlAction::Suspend,
            },
        )
        .expect("control envelope");

        assert_eq!(
            host.handle_instance_control(
                control,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.view_reconcile_failed")
        );
        assert_eq!(
            host.instances
                .get(&instance.instance_id)
                .expect("instance restored"),
            instance.clone()
        );
        assert_eq!(
            host.runtime
                .get(&InstanceAccessRequest {
                    contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
                    instance_id: instance.instance_id,
                    person_id: "person-01".to_owned(),
                    workspace_id: "workspace-01".to_owned(),
                })
                .expect("runtime restored")
                .instance
                .lifecycle,
            yichen_contracts::InstanceLifecycle::Active
        );
        assert_eq!(
            host.bindings
                .list_active("desktop-personal")
                .expect("binding retained")[0]
                .revision,
            u64::MAX
        );
    }

    #[test]
    fn author_status_publish_rejects_the_manifest_specific_size_limit() {
        let mut host = retired_journal_test_host();
        let instance = create_instance(&host, "yichen.journal");
        let mut manifest = system_journal_author_manifest();
        manifest.instance_rules.status_summary.max_bytes = 128;
        host.authors
            .replace_all(vec![manifest])
            .expect("bounded author catalog");
        let request = status_publish_request(
            "status-too-large",
            &instance.instance_id,
            1,
            journal_status(vec![
                InstanceSafeField {
                    key: "yichen.journal.active_surface_id".to_owned(),
                    value: InstanceSafeFieldValue::String(
                        "yichen.journal.surface.document".to_owned(),
                    ),
                },
                InstanceSafeField {
                    key: "yichen.journal.document_format".to_owned(),
                    value: InstanceSafeFieldValue::String("rich_text".to_owned()),
                },
                InstanceSafeField {
                    key: "yichen.journal.has_unsaved_changes".to_owned(),
                    value: InstanceSafeFieldValue::Boolean(true),
                },
                InstanceSafeField {
                    key: "yichen.journal.word_count".to_owned(),
                    value: InstanceSafeFieldValue::Integer(12),
                },
            ]),
        );

        assert_eq!(
            host.handle_status_publish(
                request,
                Some(("person-01".to_owned(), "workspace-01".to_owned())),
            ),
            Err("component.instance_status_too_large")
        );
    }

    include!("component_host_metadata_source_tests.rs");
}
