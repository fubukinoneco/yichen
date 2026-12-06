//! One owner-scoped projection of the original ModStore source authority.
//! Immutable version bytes and grants travel together; heads only admit new work.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_components::{
    ComponentAuthorCatalog, ComponentContentToolRuntimeBinding, ComponentRegistrationCandidate,
    ComponentRegistrationSource, ComponentRegistry, ComponentRuntimePackageMember,
    VerifiedComponentRuntimePackage, compile_author_manifest,
    component_content_tool_packages_from_sources,
    component_content_tool_runtime_bindings_from_manifests, validate_component_runtime_package,
};
use yichen_contracts::{
    ComponentAuthorManifest, ComponentCatalogBinding, ComponentCatalogSnapshot,
    ComponentInstanceRecord, ComponentViewportStyleSummary, InstanceStatusDraft, YichenToolPackage,
};
use yichen_mod_store::{
    PostgresModStore, RuntimeAdmissionState, RuntimeCatalogSnapshot, RuntimeFeature, RuntimeHead,
    RuntimeOwnerIdentity, RuntimePinAdmission, RuntimePinKind, RuntimeVersionPin,
    RuntimeVersionSnapshot,
};

use crate::component_package_install::ComponentRuntimeActivationPort;
use crate::ipc::{random_hex, unix_time_ms};
use crate::private_tool_worker_assets::PrivateToolWorkerAssets;

const UNAVAILABLE: &str = "component.source_unavailable";
const MISMATCH: &str = "component.source_context_mismatch";
const STALE: &str = "component.catalog_stale";
const DENIED: &str = "component.runtime_admission_denied";

type OwnerKey = (String, String);
type InstanceKey = (String, String, String);

#[derive(Default)]
pub(crate) struct DesktopComponentSourceState {
    workspaces: RwLock<BTreeMap<OwnerKey, Arc<RuntimeSourceWorkspace>>>,
    instances: Mutex<BTreeMap<InstanceKey, Arc<ComponentInstanceSourceBinding>>>,
    data_scopes: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
}

struct RuntimeSourceWorkspace {
    owner: RuntimeOwnerIdentity,
    store: Arc<PostgresModStore>,
    host_session_ref: String,
    gate: Arc<dyn ComponentRuntimeActivationPort + Send + Sync>,
    snapshot: RwLock<Option<Arc<ComponentSourceSnapshot>>>,
    refresh: Mutex<()>,
}

/// A single publish point for author/catalog/schema/renderer/Worker/grants.
/// This is an in-memory cache, never a second editable installation authority.
pub(crate) struct ComponentSourceSnapshot {
    owner: RuntimeOwnerIdentity,
    complete_heads: bool,
    source_generation: u64,
    heads: BTreeMap<String, RuntimeHead>,
    pub(crate) authors: ComponentAuthorCatalog,
    pub(crate) registry: ComponentRegistry,
    catalog: ComponentCatalogSnapshot,
    versions: BTreeMap<String, Arc<ComponentSourceVersion>>,
    unavailable: BTreeMap<String, &'static str>,
}

pub(crate) struct ComponentSourceVersion {
    owner: RuntimeOwnerIdentity,
    package: Arc<VerifiedComponentRuntimePackage>,
    granted_features: BTreeSet<RuntimeFeature>,
    content_tool_packages: Vec<YichenToolPackage>,
    content_tool_bindings: Vec<ComponentContentToolRuntimeBinding>,
    worker_assets: Option<Arc<PrivateToolWorkerAssets>>,
}

/// Only the native host constructs this binding after the original database
/// admitted its pin. It cannot be reconstructed from child-provided fields.
pub(crate) struct ComponentInstanceSourceBinding {
    instance_id: String,
    source_generation: u64,
    catalog_binding: ComponentCatalogBinding,
    canonical_runtime_ref: String,
    data_scope_ref: String,
    pin: RuntimeVersionPin,
    version: Arc<ComponentSourceVersion>,
    workspace: Arc<RuntimeSourceWorkspace>,
    work: Mutex<InstanceSourceWork>,
}

#[derive(Default)]
struct InstanceSourceWork {
    stopping: bool,
    pins: BTreeMap<String, String>,
    ordinary_task_sessions: BTreeMap<String, crate::llm_workbench::NativeWorkbenchSession>,
}

impl InstanceSourceWork {
    fn stop_and_capture_ordinary_task_sessions(
        &mut self,
    ) -> Vec<crate::llm_workbench::NativeWorkbenchSession> {
        self.stopping = true;
        self.prune_ordinary_task_sessions();
        self.ordinary_task_sessions.values().cloned().collect()
    }

    fn prune_ordinary_task_sessions(&mut self) {
        let pins = &self.pins;
        self.ordinary_task_sessions
            .retain(|session, _| pins.values().any(|original| original == session));
    }

    fn require_admission(&self) -> Result<(), &'static str> {
        if self.stopping { Err(DENIED) } else { Ok(()) }
    }

    fn prepare_retirement(&mut self) -> Result<(), &'static str> {
        self.stopping = true;
        if self.pins.is_empty() {
            Ok(())
        } else {
            Err("component.instance_work_draining")
        }
    }
}

/// The original Task/loan owner retains this across display closure. It carries
/// the original session and pin, not a serializable restart capability.
pub(crate) struct ComponentTaskSourceBinding {
    pin: RuntimeVersionPin,
    instance: Arc<ComponentInstanceSourceBinding>,
    session: crate::llm_workbench::NativeWorkbenchSession,
    original_task_ref: String,
}

pub(crate) struct ComponentTaskSourceHandoffBinding {
    pin: RuntimeVersionPin,
    task: Arc<ComponentTaskSourceBinding>,
}

#[derive(Clone, Serialize)]
pub(crate) struct ComponentInstanceSourceDescriptor {
    pub(crate) canonical_runtime_ref: String,
    pub(crate) data_scope_ref: String,
    pub(crate) person_id: String,
    pub(crate) workspace_id: String,
    pub(crate) component_id: String,
    pub(crate) component_version: String,
    pub(crate) version_digest: String,
    pub(crate) instance_id: String,
    pub(crate) source_generation: u64,
}

impl ComponentSourceVersion {
    pub(crate) fn package(&self) -> &Arc<VerifiedComponentRuntimePackage> {
        &self.package
    }

    pub(crate) fn author(&self) -> &ComponentAuthorManifest {
        self.package.author_manifest()
    }

    pub(crate) fn worker_assets(&self) -> Option<Arc<PrivateToolWorkerAssets>> {
        self.worker_assets.clone()
    }

    pub(crate) fn granted_features(&self) -> &BTreeSet<RuntimeFeature> {
        &self.granted_features
    }

    pub(crate) fn content_tool_packages(&self) -> &[YichenToolPackage] {
        &self.content_tool_packages
    }

    pub(crate) fn content_tool_bindings(&self) -> &[ComponentContentToolRuntimeBinding] {
        &self.content_tool_bindings
    }

    pub(crate) fn schema(&self, schema_ref: &str) -> Result<&Value, &'static str> {
        self.package
            .schemas()
            .get(schema_ref)
            .ok_or("component.source_schema_unavailable")
    }

    pub(crate) fn validate_status(&self, status: &InstanceStatusDraft) -> Result<(), &'static str> {
        let author = self.author();
        let schema = self.schema(&author.instance_rules.status_summary.schema_ref)?;
        yichen_components::validate_author_component_status_with_schema(author, status, schema)
            .map_err(|_| "component.instance_status_schema_mismatch")
    }

    fn permits(&self, package_id: &str, required: &[&str]) -> bool {
        let package_id = yichen_standard_tools::canonical_standard_tool_package_id(package_id);
        self.author()
            .content
            .tool_requirements
            .iter()
            .find(|declaration| {
                yichen_standard_tools::canonical_standard_tool_package_id(&declaration.package_id)
                    == package_id
            })
            .is_some_and(|declaration| {
                required.iter().all(|feature| {
                    declaration
                        .declared_feature_slices()
                        .any(|declared| declared == *feature)
                        && self.granted_features.iter().any(|grant| {
                            yichen_standard_tools::canonical_standard_tool_package_id(
                                &grant.package_id,
                            ) == package_id
                                && grant.feature_slice == *feature
                        })
                })
            })
    }
}

impl ComponentSourceSnapshot {
    pub(crate) fn with_blank_declarations(
        base: Option<&Arc<Self>>, owner: RuntimeOwnerIdentity, builtin_authors: &ComponentAuthorCatalog,
        builtin_registry: &ComponentRegistry, records: &crate::component_blank::Declarations,
    ) -> Result<Option<Arc<Self>>, &'static str> {
        if records.declarations().next().is_none() { return Ok(base.cloned()); }
        let mut authors = base.map_or(builtin_authors, |b| &b.authors).clone();
        let mut registry = base.map_or(builtin_registry, |b| &b.registry).clone();
        let raw = registry.snapshot().map_err(|_| UNAVAILABLE)?;
        let mut candidates = Vec::with_capacity(raw.components.len());
        for entry in &raw.components {
            let original = registry.resolve(&raw.catalog,&entry.component_id).map_err(|_| UNAVAILABLE)?;
            candidates.push(ComponentRegistrationCandidate {manifest:original.manifest.clone(),source:original.source.clone(),enabled:original.enabled});
        }
        let mut manifests = authors.manifests();
        for (id,name) in records.declarations() {
            let (manifest,candidate) = crate::component_blank::manifest(id,name)?;
            // Historical packages keep their provenance. A conflict cannot
            // shadow them or make the rest of the personal catalog unreadable.
            let scope = &manifest.content.style_scope;
            if manifests.iter().any(|original| original.component_id == *id ||
                original.content.style_scope == *scope || original.content.style_scope.starts_with(&format!("{scope}--")) ||
                scope.starts_with(&format!("{}--",original.content.style_scope))) { continue; }
            manifests.push(manifest);
            candidates.push(candidate);
        }
        authors.replace_all(manifests).map_err(|_| UNAVAILABLE)?;
        registry.replace_all(candidates).map_err(|_| UNAVAILABLE)?;
        let mut catalog = authors.enrich_snapshot(registry.snapshot().map_err(|_| UNAVAILABLE)?).map_err(|_| UNAVAILABLE)?;
        let generation = base.map_or(0, |b| b.source_generation);
        let versions = base.map(|b| b.versions.clone()).unwrap_or_default();
        let unavailable = base.map(|b| b.unavailable.clone()).unwrap_or_default();
        catalog.catalog = bind_catalog_identity(&catalog.catalog,catalog.catalog.generation,&owner,generation,&versions,&unavailable)?;
        catalog.validate().map_err(|_| UNAVAILABLE)?;
        Ok(Some(Arc::new(Self {owner,complete_heads:base.is_some(),source_generation:generation,
            heads:base.map(|b| b.heads.clone()).unwrap_or_default(),authors,registry,catalog,versions,unavailable})))
    }

    pub(crate) fn catalog(&self) -> &ComponentCatalogSnapshot {
        &self.catalog
    }

    pub(crate) fn owner(&self) -> &RuntimeOwnerIdentity {
        &self.owner
    }

    pub(crate) fn unavailable(&self) -> &BTreeMap<String, &'static str> {
        &self.unavailable
    }

    /// Only the complete original runtime-head snapshot proves source removal.
    /// Callers first verify this owner and handle builtins; load failures do not
    /// make a present head absent, and a missing snapshot proves no absence.
    pub(crate) fn is_confirmed_absent(&self, component_id: &str) -> bool {
        match self.heads.get(component_id) {
            None => self.complete_heads && !crate::component_blank::reserved(component_id) && self.authors.manifest(component_id).is_none(),
            Some(head) => head.admission_state == RuntimeAdmissionState::Uninstalled,
        }
    }

    fn active_version(
        &self,
        component_id: &str,
    ) -> Result<&Arc<ComponentSourceVersion>, &'static str> {
        let head = self.heads.get(component_id).ok_or(DENIED)?;
        if head.admission_state != RuntimeAdmissionState::Active {
            return Err(DENIED);
        }
        if let Some(reason) = self.unavailable.get(component_id) {
            return Err(reason);
        }
        self.versions.get(component_id).ok_or(UNAVAILABLE)
    }
}

impl ComponentInstanceSourceBinding {
    fn prepare_retirement(&self) -> Result<(), &'static str> {
        let sessions = {
            let mut work = self.work.lock().map_err(|_| UNAVAILABLE)?;
            work.stop_and_capture_ordinary_task_sessions()
        };
        // Manager observers cannot block on the database. The existing native
        // drain is a safe point even when no later Task call follows an exit.
        for session in sessions {
            if let Some(proof) = session.interruption_proof() {
                self.retire_interrupted_task_session(&session, &proof)?;
            }
        }
        let mut work = self.work.lock().map_err(|_| UNAVAILABLE)?;
        // Another original owner may have settled or abandoned this exact pin.
        // Read only its durable lifecycle; never query/replay an old Task or ACK.
        let mut settled = Vec::new();
        for (pin_id, session) in &work.pins {
            let Some(observed) = self
                .workspace
                .store
                .runtime_pin_snapshot(&self.pin.owner, pin_id)
                .map_err(store_error)?
            else {
                continue;
            };
            if observed.pin.owner != self.pin.owner
                || observed.pin.component_id != self.pin.component_id
                || observed.pin.component_version != self.pin.component_version
                || observed.pin.version_digest != self.pin.version_digest
                || observed.pin.host_session_ref != self.pin.host_session_ref
                || &observed.pin.session_ref != session
                || observed.pin.kind == RuntimePinKind::Instance
            {
                return Err(MISMATCH);
            }
            if observed.lifecycle != yichen_mod_store::RuntimePinLifecycle::Live {
                settled.push(pin_id.clone());
            }
        }
        for pin_id in settled {
            work.pins.remove(&pin_id);
        }
        work.prune_ordinary_task_sessions();
        work.prepare_retirement()
    }

    pub(crate) fn version(&self) -> &Arc<ComponentSourceVersion> {
        &self.version
    }

    pub(crate) fn pin(&self) -> &RuntimeVersionPin {
        &self.pin
    }

    pub(crate) fn catalog_binding(&self) -> &ComponentCatalogBinding {
        &self.catalog_binding
    }

    pub(crate) fn descriptor(&self) -> ComponentInstanceSourceDescriptor {
        ComponentInstanceSourceDescriptor {
            canonical_runtime_ref: self.canonical_runtime_ref.clone(),
            data_scope_ref: self.data_scope_ref.clone(),
            person_id: self.pin.owner.person_id.clone(),
            workspace_id: self.pin.owner.workspace_id.clone(),
            component_id: self.pin.component_id.clone(),
            component_version: self.pin.component_version.clone(),
            version_digest: self.pin.version_digest.clone(),
            instance_id: self.instance_id.clone(),
            source_generation: self.source_generation,
        }
    }

    pub(crate) fn resolve_style(
        &self,
        view_id: &str,
        viewport_style_id: &str,
    ) -> Result<ComponentViewportStyleSummary, &'static str> {
        let mut authors = ComponentAuthorCatalog::default();
        authors
            .replace_all(vec![self.version.author().clone()])
            .map_err(|_| UNAVAILABLE)?;
        authors
            .resolve_style(&self.pin.component_id, view_id, viewport_style_id)
            .map_err(|_| "component.viewport_style_unavailable")
    }

    pub(crate) fn permits(&self, package_id: &str, required: &[&str]) -> bool {
        self.version.permits(package_id, required)
    }

    /// Ordinary admissions re-read the durable head. An accepted loan uses its
    /// captured binding instead, so stop-new never cancels already owned work.
    pub(crate) fn require_new_admission(&self) -> Result<(), &'static str> {
        self.work
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .require_admission()?;
        let catalog = self
            .workspace
            .store
            .runtime_catalog_snapshot(&self.pin.owner)
            .map_err(|_| UNAVAILABLE)?;
        let head = catalog
            .heads
            .iter()
            .find(|head| head.component_id == self.pin.component_id)
            .ok_or(DENIED)?;
        if head.admission_state != RuntimeAdmissionState::Active {
            return Err(DENIED);
        }
        Ok(())
    }

    pub(crate) fn matches_instance(&self, instance: &ComponentInstanceRecord) -> bool {
        self.instance_id == instance.instance_id
            && self.pin.owner.person_id == instance.person_id
            && self.pin.owner.workspace_id == instance.workspace_id
            && self.pin.component_id == instance.component_id
            && self.pin.component_version == instance.component_version
            && self.version.owner == self.pin.owner
            && self.version.package.version_digest() == self.pin.version_digest
    }

    pub(crate) fn admit_task(
        self: &Arc<Self>,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        session: &crate::llm_workbench::NativeWorkbenchSession,
        original_task_ref: &str,
    ) -> Result<Arc<ComponentTaskSourceBinding>, &'static str> {
        self.admit_task_with_native_drain(scope, session, original_task_ref, false)
    }

    pub(crate) fn admit_ordinary_task(
        self: &Arc<Self>,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        session: &crate::llm_workbench::NativeWorkbenchSession,
        original_task_ref: &str,
    ) -> Result<Arc<ComponentTaskSourceBinding>, &'static str> {
        self.admit_task_with_native_drain(scope, session, original_task_ref, true)
    }

    fn admit_task_with_native_drain(
        self: &Arc<Self>,
        scope: &crate::auth::AuthenticatedInterconnectScope,
        session: &crate::llm_workbench::NativeWorkbenchSession,
        original_task_ref: &str,
        retain_for_native_drain: bool,
    ) -> Result<Arc<ComponentTaskSourceBinding>, &'static str> {
        if self.pin.owner.person_id != scope.native.owner_person_id
            || self.pin.owner.workspace_id != scope.native.personal_workspace_id
            || !session.matches_owner(scope)
            || original_task_ref.is_empty()
        {
            return Err(MISMATCH);
        }
        session.require_current()?;
        // Hold admission through the durable pin and local accounting. Native
        // destruction cannot pass its drain check in the middle of this borrow.
        let mut work = self.work.lock().map_err(|_| UNAVAILABLE)?;
        work.require_admission()?;
        let catalog = self
            .workspace
            .store
            .runtime_catalog_snapshot(&self.pin.owner)
            .map_err(store_error)?;
        let head = catalog
            .heads
            .iter()
            .find(|head| head.component_id == self.pin.component_id)
            .ok_or(DENIED)?;
        let task_key = serde_json::to_vec(&(
            &self.pin.pin_id,
            session.runtime_instance_ref(),
            original_task_ref,
        ))
        .map_err(|_| UNAVAILABLE)?;
        let admitted_at_unix_ms = unix_time_ms()?;
        if retain_for_native_drain {
            work.ordinary_task_sessions
                .insert(session.runtime_instance_ref().to_owned(), session.clone());
        }
        let admitted = admit_owned_work_pin(
            &mut work,
            &self.workspace.store,
            &self.pin.owner,
            &RuntimePinAdmission {
                pin_id: format!("component-task:{:x}", Sha256::digest(task_key)),
                component_id: self.pin.component_id.clone(),
                expected_generation: head.generation,
                kind: RuntimePinKind::Task,
                parent_pin_id: Some(self.pin.pin_id.clone()),
                host_session_ref: self.pin.host_session_ref.clone(),
                session_ref: session.runtime_instance_ref().to_owned(),
                admitted_at_unix_ms,
            },
            &self.pin.component_version,
            &self.pin.version_digest,
        );
        let pin = match admitted {
            Ok(pin) => pin,
            Err(error) => {
                work.prune_ordinary_task_sessions();
                return Err(error);
            }
        };
        if pin.component_version != self.pin.component_version
            || pin.version_digest != self.pin.version_digest
        {
            return Err(MISMATCH);
        }
        work.pins
            .insert(pin.pin_id.clone(), pin.session_ref.clone());
        Ok(Arc::new(ComponentTaskSourceBinding {
            pin,
            instance: Arc::clone(self),
            session: session.clone(),
            original_task_ref: original_task_ref.to_owned(),
        }))
    }

    /// The native submit owner retains the instance and session before pin
    /// admission. An uncertain pin commit may not have returned a Task binding.
    pub(crate) fn retire_interrupted_task_session(
        &self,
        session: &crate::llm_workbench::NativeWorkbenchSession,
        proof: &crate::llm_workbench::NativeWorkbenchInterruptionProof,
    ) -> Result<u64, &'static str> {
        if self.pin.kind != RuntimePinKind::Instance
            || self.pin.owner != self.workspace.owner
            || self.pin.host_session_ref != self.workspace.host_session_ref
        {
            return Err(MISMATCH);
        }
        retire_interrupted_task_work(&self.work, &self.pin.owner, session, proof, || {
            self.workspace
                .store
                .abandon_runtime_workbench_session(
                    &self.pin.owner,
                    &self.pin.host_session_ref,
                    session.runtime_instance_ref(),
                    unix_time_ms()?,
                )
                .map_err(store_error)
        })
    }
}

fn retire_interrupted_task_work(
    work: &Mutex<InstanceSourceWork>,
    owner: &RuntimeOwnerIdentity,
    session: &crate::llm_workbench::NativeWorkbenchSession,
    proof: &crate::llm_workbench::NativeWorkbenchInterruptionProof,
    abandon: impl FnOnce() -> Result<u64, &'static str>,
) -> Result<u64, &'static str> {
    if !proof.matches(
        &owner.person_id,
        &owner.workspace_id,
        session.runtime_instance_ref(),
    ) {
        return Err(MISMATCH);
    }
    let mut work = work.lock().map_err(|_| UNAVAILABLE)?;
    let changed = abandon()?;
    work.pins
        .retain(|_, original| original != session.runtime_instance_ref());
    work.prune_ordinary_task_sessions();
    Ok(changed)
}

impl ComponentTaskSourceBinding {
    fn unused_preparation_return_record(
        &self,
        proof: &crate::private_tool_runtime::NativePrivateToolUnusedReturnProof,
    ) -> Result<Value, &'static str> {
        self.session.require_current()?;
        if !source_pin_parent_matches(
            &self.pin,
            RuntimePinKind::Task,
            &self.instance.pin,
            RuntimePinKind::Instance,
        ) || self.pin.owner != self.instance.workspace.owner
            || self.pin.host_session_ref != self.instance.workspace.host_session_ref
            || self.pin.session_ref != self.session.runtime_instance_ref()
            || !proof.matches(
                &self.pin.owner.person_id,
                &self.pin.owner.workspace_id,
                &self.pin.component_id,
                &self.instance.instance_id,
                self.session.runtime_instance_ref(),
                &self.original_task_ref,
            )
        {
            return Err(MISMATCH);
        }
        Ok(proof.return_record())
    }

    pub(crate) fn return_unused_preparation(
        &self,
        proof: &crate::private_tool_runtime::NativePrivateToolUnusedReturnProof,
    ) -> Result<(), &'static str> {
        let returned = self.unused_preparation_return_record(proof)?;
        let mut work = self.instance.work.lock().map_err(|_| UNAVAILABLE)?;
        self.instance
            .workspace
            .store
            .finalize_runtime_pin(&self.pin, &returned, unix_time_ms()?)
            .map_err(store_error)?;
        work.pins.remove(&self.pin.pin_id);
        work.prune_ordinary_task_sessions();
        Ok(())
    }

    pub(crate) fn pin(&self) -> &RuntimeVersionPin {
        &self.pin
    }

    pub(crate) fn version(&self) -> &Arc<ComponentSourceVersion> {
        self.instance.version()
    }

    pub(crate) fn require_current(&self) -> Result<(), &'static str> {
        self.session.require_current()
    }

    pub(crate) fn retire_interrupted(
        &self,
        proof: &crate::llm_workbench::NativeWorkbenchInterruptionProof,
    ) -> Result<u64, &'static str> {
        if self.pin.kind != RuntimePinKind::Task
            || self.pin.owner != self.instance.pin.owner
            || self.pin.host_session_ref != self.instance.workspace.host_session_ref
            || self.pin.session_ref != self.session.runtime_instance_ref()
            || !proof.matches(
                &self.pin.owner.person_id,
                &self.pin.owner.workspace_id,
                &self.pin.session_ref,
            )
        {
            return Err(MISMATCH);
        }
        let mut work = self.instance.work.lock().map_err(|_| UNAVAILABLE)?;
        let changed = self
            .instance
            .workspace
            .store
            .abandon_runtime_workbench_session(
                &self.pin.owner,
                &self.pin.host_session_ref,
                &self.pin.session_ref,
                unix_time_ms()?,
            )
            .map_err(store_error)?;
        work.pins
            .retain(|_, session| session != &self.pin.session_ref);
        work.prune_ordinary_task_sessions();
        Ok(changed)
    }

    /// A native owner calls this only after its actual original Task/owner
    /// receipt was durably consumed. Merely closing a view cannot settle it.
    pub(crate) fn finalize(&self, original_settlement: &Value) -> Result<(), &'static str> {
        let mut work = self.instance.work.lock().map_err(|_| UNAVAILABLE)?;
        self.instance
            .workspace
            .store
            .finalize_runtime_pin(&self.pin, original_settlement, unix_time_ms()?)
            .map_err(store_error)?;
        work.pins.remove(&self.pin.pin_id);
        work.prune_ordinary_task_sessions();
        Ok(())
    }

    pub(crate) fn admit_handoff(
        self: &Arc<Self>,
        original_owner_ref: &str,
    ) -> Result<Arc<ComponentTaskSourceHandoffBinding>, &'static str> {
        self.session.require_current()?;
        if original_owner_ref.is_empty() {
            return Err(MISMATCH);
        }
        let mut work = self.instance.work.lock().map_err(|_| UNAVAILABLE)?;
        let catalog = self
            .instance
            .workspace
            .store
            .runtime_catalog_snapshot(&self.pin.owner)
            .map_err(store_error)?;
        let head = catalog
            .heads
            .iter()
            .find(|head| head.component_id == self.pin.component_id)
            .ok_or(DENIED)?;
        let key =
            serde_json::to_vec(&(&self.pin.pin_id, original_owner_ref)).map_err(|_| UNAVAILABLE)?;
        let pin = admit_owned_work_pin(
            &mut work,
            &self.instance.workspace.store,
            &self.pin.owner,
            &RuntimePinAdmission {
                pin_id: format!("component-handoff:{:x}", Sha256::digest(key)),
                component_id: self.pin.component_id.clone(),
                expected_generation: head.generation,
                kind: RuntimePinKind::Handoff,
                parent_pin_id: Some(self.pin.pin_id.clone()),
                host_session_ref: self.pin.host_session_ref.clone(),
                session_ref: self.pin.session_ref.clone(),
                admitted_at_unix_ms: unix_time_ms()?,
            },
            &self.pin.component_version,
            &self.pin.version_digest,
        )?;
        if pin.kind != RuntimePinKind::Handoff
            || pin.parent_pin_id.as_deref() != Some(self.pin.pin_id.as_str())
            || pin.owner != self.pin.owner
            || pin.component_version != self.pin.component_version
            || pin.version_digest != self.pin.version_digest
            || pin.session_ref != self.pin.session_ref
            || pin.host_session_ref != self.pin.host_session_ref
        {
            return Err(MISMATCH);
        }
        Ok(Arc::new(ComponentTaskSourceHandoffBinding {
            pin: {
                work.pins
                    .insert(pin.pin_id.clone(), pin.session_ref.clone());
                pin
            },
            task: Arc::clone(self),
        }))
    }
}

impl ComponentTaskSourceHandoffBinding {
    pub(crate) fn return_unused_preparation(
        &self,
        proof: &crate::private_tool_runtime::NativePrivateToolUnusedReturnProof,
    ) -> Result<(), &'static str> {
        if !source_pin_parent_matches(
            &self.pin,
            RuntimePinKind::Handoff,
            &self.task.pin,
            RuntimePinKind::Task,
        ) {
            return Err(MISMATCH);
        }
        let returned = self.task.unused_preparation_return_record(proof)?;
        let mut work = self.task.instance.work.lock().map_err(|_| UNAVAILABLE)?;
        self.task
            .instance
            .workspace
            .store
            .finalize_runtime_pin(&self.pin, &returned, unix_time_ms()?)
            .map_err(store_error)?;
        work.pins.remove(&self.pin.pin_id);
        work.prune_ordinary_task_sessions();
        Ok(())
    }

    pub(crate) fn pin(&self) -> &RuntimeVersionPin {
        &self.pin
    }

    pub(crate) fn finalize(&self, original_settlement: &Value) -> Result<(), &'static str> {
        let mut work = self.task.instance.work.lock().map_err(|_| UNAVAILABLE)?;
        self.task
            .instance
            .workspace
            .store
            .finalize_runtime_pin(&self.pin, original_settlement, unix_time_ms()?)
            .map_err(store_error)?;
        work.pins.remove(&self.pin.pin_id);
        work.prune_ordinary_task_sessions();
        Ok(())
    }

    pub(crate) fn retire_interrupted(
        &self,
        proof: &crate::llm_workbench::NativeWorkbenchInterruptionProof,
    ) -> Result<u64, &'static str> {
        self.task.retire_interrupted(proof)
    }
}

fn source_pin_parent_matches(
    pin: &RuntimeVersionPin,
    kind: RuntimePinKind,
    parent: &RuntimeVersionPin,
    parent_kind: RuntimePinKind,
) -> bool {
    pin.kind == kind
        && parent.kind == parent_kind
        && pin.parent_pin_id.as_deref() == Some(parent.pin_id.as_str())
        && pin.owner == parent.owner
        && pin.component_id == parent.component_id
        && pin.component_version == parent.component_version
        && pin.version_digest == parent.version_digest
        && pin.host_session_ref == parent.host_session_ref
        && (kind == RuntimePinKind::Task || pin.session_ref == parent.session_ref)
}

impl DesktopComponentSourceState {
    /// Native startup/identity assembly supplies the original ModStore and its
    /// original install host session. No renderer command exposes this method.
    pub(crate) fn bind_workspace(
        &self,
        owner: RuntimeOwnerIdentity,
        store: Arc<PostgresModStore>,
        host_session_ref: String,
        gate: Arc<dyn ComponentRuntimeActivationPort + Send + Sync>,
    ) -> Result<(), &'static str> {
        owner.validate().map_err(|_| MISMATCH)?;
        if host_session_ref.is_empty() {
            return Err(MISMATCH);
        }
        let key = owner_key(&owner);
        let mut workspaces = self.workspaces.write().map_err(|_| UNAVAILABLE)?;
        if let Some(previous) = workspaces.get(&key) {
            if !Arc::ptr_eq(&previous.store, &store)
                || previous.host_session_ref != host_session_ref
            {
                return Err(MISMATCH);
            }
            return Ok(());
        }
        workspaces.insert(
            key,
            Arc::new(RuntimeSourceWorkspace {
                owner,
                store,
                host_session_ref,
                gate,
                snapshot: RwLock::new(None),
                refresh: Mutex::new(()),
            }),
        );
        Ok(())
    }

    pub(crate) fn snapshot(
        &self,
        person_id: &str,
        workspace_id: &str,
        builtin_authors: &ComponentAuthorCatalog,
        builtin_registry: &ComponentRegistry,
    ) -> Result<Option<Arc<ComponentSourceSnapshot>>, &'static str> {
        let Some(workspace) = self.workspace(person_id, workspace_id)? else {
            return Ok(None);
        };
        let _refresh = workspace.refresh.lock().map_err(|_| UNAVAILABLE)?;
        let catalog = workspace
            .store
            .runtime_catalog_snapshot(&workspace.owner)
            .map_err(|_| UNAVAILABLE)?;
        let previous = workspace.snapshot.read().map_err(|_| UNAVAILABLE)?.clone();
        let generation = catalog.generation;
        let next = refresh_source_snapshot(
            &workspace.owner,
            previous.as_ref(),
            catalog,
            builtin_authors,
            builtin_registry,
            |head| capture_source_version(&workspace, generation, head),
        )?;
        let mut published = workspace.snapshot.write().map_err(|_| UNAVAILABLE)?;
        // Only this owner-scoped refresh lock publishes. The Arc assignment is
        // the sole switch; readers cannot observe partially replaced registries.
        *published = Some(Arc::clone(&next));
        Ok(Some(next))
    }

    pub(crate) fn invalidate_workspace(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<(), &'static str> {
        if let Some(workspace) = self.workspace(person_id, workspace_id)? {
            let _refresh = workspace.refresh.lock().map_err(|_| UNAVAILABLE)?;
            *workspace.snapshot.write().map_err(|_| UNAVAILABLE)? = None;
        }
        Ok(())
    }

    pub(crate) fn instance_binding(
        &self,
        instance: &ComponentInstanceRecord,
    ) -> Result<Option<Arc<ComponentInstanceSourceBinding>>, &'static str> {
        let key = instance_key(instance);
        let instances = self.instances.lock().map_err(|_| UNAVAILABLE)?;
        let Some(binding) = instances.get(&key) else {
            return Ok(None);
        };
        if !binding.matches_instance(instance) {
            return Err(MISMATCH);
        }
        Ok(Some(Arc::clone(binding)))
    }

    /// Called before a new instance is exposed. The exact original head CAS,
    /// not a cached catalog or child declaration, selects its code version.
    pub(crate) fn bind_created_instance(
        &self,
        snapshot: &Arc<ComponentSourceSnapshot>,
        instance: &ComponentInstanceRecord,
    ) -> Result<Option<Arc<ComponentInstanceSourceBinding>>, &'static str> {
        if snapshot.owner.person_id != instance.person_id
            || snapshot.owner.workspace_id != instance.workspace_id
        {
            return Err(MISMATCH);
        }
        if let Some(existing) = self.instance_binding(instance)? {
            existing.require_new_admission()?;
            return Ok(Some(existing));
        }
        if !snapshot.heads.contains_key(&instance.component_id) {
            return Ok(None);
        }
        let version = snapshot.active_version(&instance.component_id)?;
        if version.author().component_version != instance.component_version {
            return Err(STALE);
        }
        let workspace = self
            .workspace(&instance.person_id, &instance.workspace_id)?
            .ok_or(UNAVAILABLE)?;
        let head = snapshot.heads.get(&instance.component_id).ok_or(DENIED)?;
        let pin_id = format!(
            "component-instance:{}:{}",
            workspace.host_session_ref, instance.instance_id
        );
        let canonical_runtime_ref = format!("component-runtime:{}", random_hex(32)?);
        let data_scope_ref = self.data_scope_ref(&snapshot.owner, &instance.component_id)?;
        let pin = admit_version_pin(
            &workspace.store,
            &snapshot.owner,
            &RuntimePinAdmission {
                pin_id,
                component_id: instance.component_id.clone(),
                expected_generation: head.generation,
                kind: RuntimePinKind::Instance,
                parent_pin_id: None,
                host_session_ref: workspace.host_session_ref.clone(),
                session_ref: workspace.host_session_ref.clone(),
                admitted_at_unix_ms: unix_time_ms()?,
            },
            &version.author().component_version,
            version.package().version_digest(),
        )?;
        verify_pin(&pin, instance, version)?;
        let binding = Arc::new(ComponentInstanceSourceBinding {
            instance_id: instance.instance_id.clone(),
            source_generation: snapshot.source_generation,
            catalog_binding: snapshot.catalog.catalog.clone(),
            canonical_runtime_ref,
            data_scope_ref,
            pin,
            version: Arc::clone(version),
            workspace,
            work: Mutex::new(InstanceSourceWork::default()),
        });
        let mut instances = self.instances.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(previous) = instances.get(&instance_key(instance)) {
            if !previous.matches_instance(instance) {
                return Err(MISMATCH);
            }
            return Ok(Some(Arc::clone(previous)));
        }
        instances.insert(instance_key(instance), Arc::clone(&binding));
        Ok(Some(binding))
    }

    /// Stop new borrows before attempting native instance destruction. Existing
    /// Task/owner pins are released only by their original settlement paths.
    pub(crate) fn prepare_instance_retirement(
        &self,
        instance: &ComponentInstanceRecord,
    ) -> Result<(), &'static str> {
        if let Some(binding) = self.instance_binding(instance)? {
            binding.prepare_retirement()?;
        }
        Ok(())
    }

    pub(crate) fn stopped_component_instances(
        &self,
        person_id: &str,
        workspace_id: &str,
        component_id: &str,
    ) -> Result<Vec<String>, &'static str> {
        let workspace = self
            .workspace(person_id, workspace_id)?
            .ok_or(UNAVAILABLE)?;
        let catalog = workspace
            .store
            .runtime_catalog_snapshot(&workspace.owner)
            .map_err(store_error)?;
        let head = catalog
            .heads
            .iter()
            .find(|head| head.component_id == component_id)
            .ok_or(DENIED)?;
        if head.admission_state == RuntimeAdmissionState::Active {
            return Err(DENIED);
        }
        Ok(self
            .instances
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .values()
            .filter(|binding| {
                binding.pin.owner == workspace.owner && binding.pin.component_id == component_id
            })
            .map(|binding| binding.instance_id.clone())
            .collect())
    }

    /// Actual native instance cleanup, never a window-close or child release.
    pub(crate) fn finalize_instance(
        &self,
        instance: &ComponentInstanceRecord,
        creation_rolled_back: bool,
    ) -> Result<(), &'static str> {
        let Some(binding) = self.instance_binding(instance)? else {
            return Ok(());
        };
        let mut work = binding.work.lock().map_err(|_| UNAVAILABLE)?;
        work.prepare_retirement()?;
        let settlement = serde_json::json!({
            "kind": if creation_rolled_back { "native_instance_creation_rolled_back" } else { "native_instance_owner_destroyed" },
            "instance_id": instance.instance_id,
            "component_id": instance.component_id,
            "component_version": instance.component_version,
            "person_id": instance.person_id,
            "workspace_id": instance.workspace_id,
            "physical_execution_ended": false,
        });
        binding
            .workspace
            .store
            .finalize_runtime_pin(&binding.pin, &settlement, unix_time_ms()?)
            .map_err(|_| UNAVAILABLE)?;
        self.instances
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .remove(&instance_key(instance));
        Ok(())
    }

    /// Logout revokes only in-memory authority. Durable pins and immutable bytes
    /// are not settled or deleted by an identity/view transition.
    pub(crate) fn revoke_person(&self, person_id: &str) -> Result<(), &'static str> {
        self.workspaces
            .write()
            .map_err(|_| UNAVAILABLE)?
            .retain(|(person, _), _| person != person_id);
        self.instances
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .retain(|(person, _, _), _| person != person_id);
        self.data_scopes
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .remove(person_id);
        Ok(())
    }

    fn workspace(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<Option<Arc<RuntimeSourceWorkspace>>, &'static str> {
        Ok(self
            .workspaces
            .read()
            .map_err(|_| UNAVAILABLE)?
            .get(&(person_id.to_owned(), workspace_id.to_owned()))
            .cloned())
    }

    fn data_scope_ref(
        &self,
        owner: &RuntimeOwnerIdentity,
        component_id: &str,
    ) -> Result<String, &'static str> {
        let mut scopes = self.data_scopes.lock().map_err(|_| UNAVAILABLE)?;
        // This is only the original person/component data-owner label, not an
        // authorization token or a filesystem object-identity proof. Document
        // queues additionally use the complete original component-relative root.
        let components = scopes.entry(owner.person_id.clone()).or_default();
        if let Some(reference) = components.get(component_id) {
            return Ok(reference.clone());
        }
        let reference = format!("component-data-scope:{}", random_hex(32)?);
        components.insert(component_id.to_owned(), reference.clone());
        Ok(reference)
    }
}

fn refresh_source_snapshot(
    owner: &RuntimeOwnerIdentity,
    previous: Option<&Arc<ComponentSourceSnapshot>>,
    source: RuntimeCatalogSnapshot,
    builtin_authors: &ComponentAuthorCatalog,
    builtin_registry: &ComponentRegistry,
    mut load: impl FnMut(&RuntimeHead) -> Result<ComponentSourceVersion, &'static str>,
) -> Result<Arc<ComponentSourceSnapshot>, &'static str> {
    let Some(previous) =
        previous.filter(|previous| previous.source_generation == source.generation)
    else {
        return assemble_source_snapshot(owner, source, builtin_authors, builtin_registry, load)
            .map(Arc::new);
    };
    if &previous.owner != owner {
        return Err(MISMATCH);
    }
    if !previous
        .unavailable
        .values()
        .any(|reason| transient_workbench_admission_failure(reason))
    {
        return Ok(Arc::clone(previous));
    }
    // Only the two original gate failures are rechecked by this normal read.
    // Preserve admitted versions first so a recovered package cannot displace
    // a successful source; permanent failures never call the loader again.
    let mut heads = previous.heads.values().cloned().collect::<Vec<_>>();
    heads.sort_by_key(|head| !previous.versions.contains_key(&head.component_id));
    let next = assemble_source_snapshot_from_versions(
        owner,
        RuntimeCatalogSnapshot {
            generation: previous.source_generation,
            heads,
        },
        builtin_authors,
        builtin_registry,
        |head| {
            if let Some(version) = previous.versions.get(&head.component_id) {
                return Ok(Arc::clone(version));
            }
            let reason = *previous
                .unavailable
                .get(&head.component_id)
                .ok_or(UNAVAILABLE)?;
            if transient_workbench_admission_failure(reason) {
                load(head).map(Arc::new)
            } else {
                Err(reason)
            }
        },
    )?;
    if next.catalog.catalog == previous.catalog.catalog && next.unavailable == previous.unavailable
    {
        return Ok(Arc::clone(previous));
    }
    Ok(Arc::new(next))
}

fn transient_workbench_admission_failure(reason: &str) -> bool {
    matches!(
        reason,
        "llm.workbench.state_unavailable" | "llm.workbench.runtime_unavailable"
    )
}

fn assemble_source_snapshot(
    owner: &RuntimeOwnerIdentity,
    source: RuntimeCatalogSnapshot,
    builtin_authors: &ComponentAuthorCatalog,
    builtin_registry: &ComponentRegistry,
    mut load: impl FnMut(&RuntimeHead) -> Result<ComponentSourceVersion, &'static str>,
) -> Result<ComponentSourceSnapshot, &'static str> {
    assemble_source_snapshot_from_versions(
        owner,
        source,
        builtin_authors,
        builtin_registry,
        |head| load(head).map(Arc::new),
    )
}

fn assemble_source_snapshot_from_versions(
    owner: &RuntimeOwnerIdentity,
    source: RuntimeCatalogSnapshot,
    builtin_authors: &ComponentAuthorCatalog,
    builtin_registry: &ComponentRegistry,
    mut load: impl FnMut(&RuntimeHead) -> Result<Arc<ComponentSourceVersion>, &'static str>,
) -> Result<ComponentSourceSnapshot, &'static str> {
    let mut versions = BTreeMap::new();
    let mut heads = BTreeMap::new();
    let mut unavailable = BTreeMap::new();
    let mut manifests = builtin_authors.manifests();
    let builtin = builtin_registry.snapshot().map_err(|_| UNAVAILABLE)?;
    let base_generation = builtin_authors
        .enrich_snapshot(builtin.clone())
        .map_err(|_| UNAVAILABLE)?
        .catalog
        .generation;
    let mut authors = builtin_authors.clone();
    let mut registry = builtin_registry.clone();
    let mut candidates = builtin
        .components
        .iter()
        .map(|summary| {
            let component = builtin_registry
                .resolve(&builtin.catalog, &summary.component_id)
                .map_err(|_| UNAVAILABLE)?;
            Ok(ComponentRegistrationCandidate {
                manifest: component.manifest.clone(),
                source: component.source.clone(),
                enabled: component.enabled,
            })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    for head in source.heads {
        if heads.contains_key(&head.component_id)
            || builtin_authors.manifest(&head.component_id).is_some()
        {
            return Err(MISMATCH);
        }
        let version = match load(&head) {
            Ok(version) => version,
            Err(reason) => {
                unavailable.insert(head.component_id.clone(), reason);
                heads.insert(head.component_id.clone(), head);
                continue;
            }
        };
        let author = version.author();
        if version.owner != *owner
            || author.component_id != head.component_id
            || author.component_version != head.component_version
        {
            unavailable.insert(head.component_id.clone(), MISMATCH);
            heads.insert(head.component_id.clone(), head);
            continue;
        }
        let bundle_id = version
            .package
            .descriptor()
            .renderers
            .first()
            .ok_or(UNAVAILABLE)?
            .bundle_id
            .clone();
        let candidate = ComponentRegistrationCandidate {
            manifest: compile_author_manifest(author).map_err(|_| UNAVAILABLE)?,
            source: ComponentRegistrationSource::TrustedLocal {
                installation_id: source_installation_id(owner, &head.component_id),
                provider_id: author.provider_id.clone(),
                package_hash: version.package.version_digest().to_owned(),
                bundle_id,
            },
            enabled: head.admission_state == RuntimeAdmissionState::Active,
        };
        let mut next_manifests = manifests.clone();
        next_manifests.push(author.clone());
        let mut next_candidates = candidates.clone();
        next_candidates.push(candidate);
        let mut next_authors = builtin_authors.clone();
        let mut next_registry = builtin_registry.clone();
        if next_authors.replace_all(next_manifests.clone()).is_err()
            || next_registry.replace_all(next_candidates.clone()).is_err()
        {
            unavailable.insert(
                head.component_id.clone(),
                "component.source_registration_conflict",
            );
            heads.insert(head.component_id.clone(), head);
            continue;
        }
        authors = next_authors;
        registry = next_registry;
        manifests = next_manifests;
        candidates = next_candidates;
        versions.insert(head.component_id.clone(), version);
        heads.insert(head.component_id.clone(), head);
    }
    let mut catalog = authors
        .enrich_snapshot(registry.snapshot().map_err(|_| UNAVAILABLE)?)
        .map_err(|_| UNAVAILABLE)?;
    catalog.catalog = bind_catalog_identity(
        &catalog.catalog,
        base_generation,
        owner,
        source.generation,
        &versions,
        &unavailable,
    )?;
    catalog.validate().map_err(|_| UNAVAILABLE)?;
    Ok(ComponentSourceSnapshot {
        owner: owner.clone(),
        complete_heads: true,
        source_generation: source.generation,
        heads,
        authors,
        registry,
        catalog,
        versions,
        unavailable,
    })
}

fn capture_source_version(
    workspace: &RuntimeSourceWorkspace,
    source_generation: u64,
    head: &RuntimeHead,
) -> Result<ComponentSourceVersion, &'static str> {
    let stored = workspace
        .store
        .runtime_version_snapshot(
            &workspace.owner,
            &head.component_id,
            &head.component_version,
        )
        .map_err(|_| UNAVAILABLE)?;
    let context =
        crate::component_package_install::ComponentRuntimeActivationContext::from_source_snapshot(
            source_generation,
            head,
            stored.clone(),
        )?;
    let version = verify_source_version(&workspace.owner, stored)?;
    validate_runtime_source_transition(version.package(), context.previous_version.as_ref())?;
    // The real host gate still proves current providers and realm availability.
    // Byte closure and package-provided bootstrap agreement are not that proof.
    workspace.gate.validate_activation(
        version.package(),
        &version.granted_features.iter().cloned().collect::<Vec<_>>(),
        &context,
    )?;
    Ok(version)
}

fn verify_source_version(
    owner: &RuntimeOwnerIdentity,
    stored: RuntimeVersionSnapshot,
) -> Result<ComponentSourceVersion, &'static str> {
    if &stored.owner != owner {
        return Err(MISMATCH);
    }
    stored
        .material
        .verify_members(&stored.members)
        .map_err(|_| UNAVAILABLE)?;
    stored
        .material
        .validate_grants(&stored.granted_features)
        .map_err(|_| DENIED)?;
    let package = validate_component_runtime_package(stored.members.iter().map(|(path, bytes)| {
        ComponentRuntimePackageMember {
            path: path.clone(),
            bytes: bytes.to_vec(),
        }
    }))
    .map_err(|_| UNAVAILABLE)?;
    if package.version_digest() != stored.material.version_digest
        || package.author_manifest().component_id != stored.material.component_id
        || package.author_manifest().component_version != stored.material.component_version
        || package.author_manifest().provider_id != stored.material.provider_id
        || package.metadata().package_id != stored.material.package_id
    {
        return Err(MISMATCH);
    }
    let expected_material = yichen_mod_store::RuntimePackageMaterial::from_verified_members(
        package.author_manifest(),
        &package.metadata().package_id,
        package.version_digest().to_owned(),
        package.members(),
    )
    .map_err(|_| UNAVAILABLE)?;
    if expected_material != stored.material {
        return Err(MISMATCH);
    }
    let schemas = package
        .schemas()
        .iter()
        .map(|(reference, value)| {
            (
                (
                    package.author_manifest().component_id.clone(),
                    reference.clone(),
                ),
                value.clone(),
            )
        })
        .collect();
    let content_tool_packages = component_content_tool_packages_from_sources(
        vec![package.author_manifest().clone()],
        schemas,
    )
    .map_err(|_| "component.source_content_schema_invalid")?;
    let content_tool_bindings = component_content_tool_runtime_bindings_from_manifests(&[package
        .author_manifest()
        .clone()])
    .map_err(|_| "component.source_content_schema_invalid")?;
    let worker_assets =
        PrivateToolWorkerAssets::from_verified_runtime_package(&package)?.map(Arc::new);
    Ok(ComponentSourceVersion {
        owner: owner.clone(),
        package: Arc::new(package),
        granted_features: stored.granted_features.into_iter().collect(),
        content_tool_packages,
        content_tool_bindings,
        worker_assets,
    })
}

/// Checks code-replacement identity and same-release byte immutability only.
/// Success is not saved-data compatibility or migration approval: there is no
/// arbitrary private business-data schema contract here. Callers must validate
/// or convert actual saved formats through their own explicit contracts; SDK,
/// document_formats, status schemas, or clearing instances cannot replace that.
pub(crate) fn validate_runtime_source_transition(
    package: &VerifiedComponentRuntimePackage,
    previous: Option<&RuntimeVersionSnapshot>,
) -> Result<(), &'static str> {
    if crate::component_blank::reserved(&package.author_manifest().component_id) {
        return Err("component.blank_identity_reserved");
    }
    let Some(previous) = previous else {
        return Ok(());
    };
    let author = package.author_manifest();
    if previous.material.component_id != author.component_id
        || previous.material.provider_id != author.provider_id
    {
        return Err(MISMATCH);
    }
    if previous.material.component_version == author.component_version
        && previous.material.version_digest != package.version_digest()
    {
        return Err("component.runtime_version_immutable");
    }
    Ok(())
}

fn verify_pin(
    pin: &RuntimeVersionPin,
    instance: &ComponentInstanceRecord,
    version: &ComponentSourceVersion,
) -> Result<(), &'static str> {
    if pin.owner != version.owner
        || pin.owner.person_id != instance.person_id
        || pin.owner.workspace_id != instance.workspace_id
        || pin.component_id != instance.component_id
        || pin.component_version != instance.component_version
        || pin.version_digest != version.package.version_digest()
        || pin.kind != RuntimePinKind::Instance
        || pin.parent_pin_id.is_some()
    {
        return Err(MISMATCH);
    }
    Ok(())
}

fn admit_version_pin(
    store: &PostgresModStore,
    owner: &RuntimeOwnerIdentity,
    admission: &RuntimePinAdmission,
    component_version: &str,
    version_digest: &str,
) -> Result<RuntimeVersionPin, &'static str> {
    let expected = RuntimeVersionPin {
        pin_id: admission.pin_id.clone(),
        component_id: admission.component_id.clone(),
        component_version: component_version.to_owned(),
        version_digest: version_digest.to_owned(),
        owner: owner.clone(),
        kind: admission.kind,
        parent_pin_id: admission.parent_pin_id.clone(),
        session_ref: admission.session_ref.clone(),
        host_session_ref: admission.host_session_ref.clone(),
    };
    match store.admit_runtime_pin(owner, admission) {
        Ok(pin) => {
            if pin == expected {
                Ok(pin)
            } else {
                Err(MISMATCH)
            }
        }
        Err(error) if error.kind() == yichen_mod_store::ModStoreErrorKind::EffectUncertain => {
            // Read only the original identifier. No second admission, changed
            // identifier, replayed Task or inferred NoEffect follows uncertainty.
            let observed = store
                .runtime_pin_snapshot(owner, &admission.pin_id)
                .map_err(|_| "component.source_effect_uncertain")?;
            reconcile_pin_readback(&expected, observed)
        }
        Err(error) => Err(store_error(error)),
    }
}

fn admit_owned_work_pin(
    work: &mut InstanceSourceWork,
    store: &PostgresModStore,
    owner: &RuntimeOwnerIdentity,
    admission: &RuntimePinAdmission,
    component_version: &str,
    version_digest: &str,
) -> Result<RuntimeVersionPin, &'static str> {
    let previous = work
        .pins
        .insert(admission.pin_id.clone(), admission.session_ref.clone());
    match admit_version_pin(store, owner, admission, component_version, version_digest) {
        Ok(pin) => Ok(pin),
        Err(error) => {
            // An uncertain commit or a conflicting observed identity cannot be
            // converted into no outstanding work by dropping the local borrow.
            if !matches!(error, "component.source_effect_uncertain" | MISMATCH) {
                if let Some(previous) = previous {
                    work.pins.insert(admission.pin_id.clone(), previous);
                } else {
                    work.pins.remove(&admission.pin_id);
                }
            }
            Err(error)
        }
    }
}

fn reconcile_pin_readback(
    expected: &RuntimeVersionPin,
    observed: Option<yichen_mod_store::RuntimePinSnapshot>,
) -> Result<RuntimeVersionPin, &'static str> {
    match observed {
        Some(observed)
            if observed.lifecycle == yichen_mod_store::RuntimePinLifecycle::Live
                && observed.pin == *expected =>
        {
            Ok(observed.pin)
        }
        _ => Err("component.source_effect_uncertain"),
    }
}

fn bind_catalog_identity(
    catalog: &ComponentCatalogBinding,
    base_generation: u64,
    owner: &RuntimeOwnerIdentity,
    generation: u64,
    versions: &BTreeMap<String, Arc<ComponentSourceVersion>>,
    unavailable: &BTreeMap<String, &'static str>,
) -> Result<ComponentCatalogBinding, &'static str> {
    let grants = versions
        .iter()
        .map(|(id, version)| (id, &version.granted_features))
        .collect::<BTreeMap<_, _>>();
    let bytes = serde_json::to_vec(&serde_json::json!({ "catalog": catalog, "owner": owner,
        "source_generation": generation, "grants": grants, "unavailable": unavailable }))
    .map_err(|_| UNAVAILABLE)?;
    Ok(ComponentCatalogBinding {
        generation: base_generation.checked_add(generation).ok_or(UNAVAILABLE)?,
        catalog_hash: format!("{:x}", Sha256::digest(bytes)),
    })
}

fn source_installation_id(owner: &RuntimeOwnerIdentity, component_id: &str) -> String {
    let bytes = serde_json::to_vec(&(&owner.person_id, &owner.workspace_id, component_id))
        .expect("string tuple serializes");
    format!("installed-{:x}", Sha256::digest(bytes))
}

fn owner_key(owner: &RuntimeOwnerIdentity) -> OwnerKey {
    (owner.person_id.clone(), owner.workspace_id.clone())
}

fn store_error(error: yichen_mod_store::ModStoreError) -> &'static str {
    use yichen_mod_store::ModStoreErrorKind;
    match error.kind() {
        ModStoreErrorKind::IntegrityMismatch | ModStoreErrorKind::CorruptRecord => {
            "component.source_integrity_mismatch"
        }
        ModStoreErrorKind::Unauthorized => MISMATCH,
        ModStoreErrorKind::StateConflict => DENIED,
        ModStoreErrorKind::NotFound => "component.source_version_missing",
        ModStoreErrorKind::EffectUncertain => "component.source_effect_uncertain",
        ModStoreErrorKind::InvalidInput => "component.source_invalid",
        ModStoreErrorKind::Unavailable | ModStoreErrorKind::DatabaseFailure => UNAVAILABLE,
    }
}

fn instance_key(instance: &ComponentInstanceRecord) -> InstanceKey {
    (
        instance.person_id.clone(),
        instance.workspace_id.clone(),
        instance.instance_id.clone(),
    )
}

#[cfg(test)]
#[path = "component_source_snapshot_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "component_task_source_retirement_tests.rs"]
mod task_source_retirement_tests;
