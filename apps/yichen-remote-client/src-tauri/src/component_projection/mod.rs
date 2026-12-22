mod port;
#[cfg(test)]
mod tests;
mod transport;
mod tool_port;
mod close_port;

use std::collections::BTreeMap;
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, OnceLock, TryLockError,
    atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use yichen_contracts::*;
use yichen_interconnect::client::{ClientError, random_hex};

use crate::{
    RemoteClient, SourceSelection,
    state::{NativeWork, Scope},
};
pub(crate) use port::{AdmittedRequest, PortLease};
use transport::Route;

pub(crate) fn parse_author_request(body: &str) -> Result<String, &'static str> {
    if body.len() > port::MAX_MESSAGE_BYTES {
        return Err("component.port_message_too_large");
    }
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "component.port_request_invalid")?;
    value
        .get("request_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 96
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(str::to_owned)
        .ok_or("component.port_request_invalid")
}

const MAX_VIEWS: usize = 8;
pub(crate) const MAX_CATALOG_BYTES: usize = 262_144;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundledCatalog {
    schema_version: u16,
    entries: Vec<BundledRenderer>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundledRenderer {
    pub component_id: String,
    pub component_version: String,
    pub renderer_id: String,
    pub view_ids: Vec<String>,
    pub viewport_style_ids: Vec<String>,
    pub script_path: String,
    pub style_path: String,
}

impl BundledCatalog {
    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err("component.local_catalog_invalid");
        }
        let catalog: Self =
            serde_json::from_slice(bytes).map_err(|_| "component.local_catalog_invalid")?;
        if catalog.schema_version != 1
            || catalog.entries.len() > 128
            || catalog.entries.iter().any(|entry| {
                !bounded_id(&entry.component_id)
                    || !bounded_id(&entry.component_version)
                    || !bounded_id(&entry.renderer_id)
                    || entry.view_ids.is_empty()
                    || entry.view_ids.len() > 32
                    || !entry.view_ids.iter().all(|id| bounded_id(id))
                    || entry.viewport_style_ids.is_empty()
                    || entry.viewport_style_ids.len() > 32
                    || !entry.viewport_style_ids.iter().all(|id| bounded_id(id))
                    || !asset_path(&entry.script_path, ".js")
                    || !asset_path(&entry.style_path, ".css")
            })
        {
            return Err("component.local_catalog_invalid");
        }
        Ok(catalog)
    }

    fn supports(&self, component: &str, version: &str, view: &str, style: &str) -> bool {
        self.entries.iter().any(|entry| {
            entry.component_id == component
                && entry.component_version == version
                && entry.view_ids.iter().any(|id| id == view)
                && entry.viewport_style_ids.iter().any(|id| id == style)
        })
    }

    pub fn resolve(&self, binding: &ComponentViewBinding) -> Result<BundledRenderer, &'static str> {
        let ComponentRenderTarget::HostBuiltin { renderer_id } = &binding.render_target else {
            return Err("component.renderer_unsupported");
        };
        let mut matching = self.entries.iter().filter(|entry| {
            entry.component_id == binding.component_id
                && entry.component_version == binding.component_version
                && entry.renderer_id == *renderer_id
                && entry.view_ids.contains(&binding.view_id)
                && entry
                    .viewport_style_ids
                    .contains(&binding.viewport_style_id)
        });
        let entry = matching.next().ok_or("component.renderer_unsupported")?;
        if matching.next().is_some() {
            return Err("component.local_catalog_invalid");
        }
        Ok(entry.clone())
    }
}

fn bounded_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
}

fn asset_path(path: &str, suffix: &str) -> bool {
    path.strip_prefix("component-author/")
        .and_then(|name| name.strip_suffix(suffix))
        .is_some_and(|name| {
            !name.is_empty()
                && name.len() <= 96
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OpenRequest {
    pub component_id: String,
    pub component_version: String,
    pub view_id: Option<String>,
    pub viewport_style_id: Option<String>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[serde(default)]
    pub canonical_file_media_seed: Option<crate::native_files::media_port::CanonicalFileMediaRequest>,
}

#[derive(Serialize)]
pub(crate) struct ProjectionDescriptor {
    pub port_id: String,
    pub instance_id: String,
    pub binding: ComponentViewBinding,
}

impl PortLease {
    pub fn descriptor(&self) -> ProjectionDescriptor {
        ProjectionDescriptor {
            port_id: self.id.clone(),
            instance_id: self.instance.instance_id.clone(),
            binding: self.binding.clone(),
        }
    }
    pub fn profile_root(&self) -> std::path::PathBuf {
        self.route
            .client
            .core
            .root
            .join("component-projections")
            .join(&self.id)
    }
}

#[derive(Clone)]
pub(crate) struct ComponentProjectionOwner {
    client: RemoteClient,
    generation: Arc<AtomicU64>,
    ports: Arc<Mutex<BTreeMap<String, Arc<ViewSlot>>>>,
    retirement: Arc<Mutex<()>>,
    closing: Arc<AtomicBool>,
}

const OPENING: u8 = 0;
const UNCERTAIN: u8 = 1;
const READY: u8 = 2;
const RETIRED: u8 = 3;

// One original view slot, not a second task queue. Facts survive UI retirement for this native process.
struct ViewSlot {
    id: String,
    scope: Scope,
    request: OpenRequest,
    generation: u64,
    state: AtomicU8,
    inflight: AtomicBool,
    open_finished: (Mutex<()>, Condvar),
    ui_dropped: AtomicBool,
    ui_created: AtomicBool,
    has_intent: AtomicBool,
    complete: AtomicBool,
    route: OnceLock<Arc<Route>>,
    instance: OnceLock<ComponentInstanceRecord>,
    close: close_port::ClosePortState,
    port: OnceLock<Arc<PortLease>>,
    progress: Mutex<OpenProgress>,
}

#[derive(Clone, Default)]
struct OpenProgress {
    create: Option<WorkspaceRemoteCapabilityInvokeRequest>,
    activate: Option<WorkspaceRemoteCapabilityInvokeRequest>,
    binding: Option<ComponentViewBinding>,
    view: String,
    style: String,
}

impl ViewSlot {
    fn retire(&self) {
        self.state.store(RETIRED, Ordering::Release);
        if let Some(port) = self.port.get() {
            port.retire();
        }
    }

    fn unresolved(&self) -> bool {
        self.has_intent.load(Ordering::Acquire) && !self.complete.load(Ordering::Acquire)
            && !self.close.confirmed()
    }

    fn releasable(&self) -> bool {
        release_allowed(
            self.state.load(Ordering::Acquire),
            self.inflight.load(Ordering::Acquire),
            self.ui_dropped.load(Ordering::Acquire),
            self.unresolved(),
            self.instance.get().is_none() || self.close.confirmed(),
        )
    }

    fn wait_for_original_open(&self, deadline: Option<Instant>) -> Result<(), ClientError> {
        if !self.inflight.load(Ordering::Acquire) { return Ok(()); }
        let deadline = deadline.ok_or("component.view_cleanup_pending")?;
        let guard = self.open_finished.0.lock().map_err(|_| "component.port_unavailable")?;
        let (_guard, _) = self.open_finished.1.wait_timeout_while(guard,
            deadline.saturating_duration_since(Instant::now()), |_| self.inflight.load(Ordering::Acquire))
            .map_err(|_| "component.port_unavailable")?;
        if self.inflight.load(Ordering::Acquire) { return Err("component.view_cleanup_pending".into()); }
        Ok(())
    }

    fn same_owner_component(&self, scope: &Scope, request: &OpenRequest) -> bool {
        self.scope.workspace_id == scope.workspace_id
            && self.scope.material.identity.identity().person_id()
                == scope.material.identity.identity().person_id()
            && self.scope.material.device.license().device_id()
                == scope.material.device.license().device_id()
            && self.request.component_id == request.component_id
    }
}

fn try_lock_error<T>(error: TryLockError<T>) -> &'static str {
    match error {
        TryLockError::WouldBlock => "remote.control_busy",
        TryLockError::Poisoned(_) => "component.port_unavailable",
    }
}

fn release_allowed(state: u8, inflight: bool, ui_dropped: bool, unresolved: bool, host_closed: bool) -> bool {
    state == RETIRED && !inflight && ui_dropped && !unresolved && host_closed
}

fn existing_slot_error(state: u8, unresolved: bool) -> Option<&'static str> {
    if unresolved || state == UNCERTAIN {
        Some("remote.mutation_outcome_unknown")
    } else if state == RETIRED {
        Some("component.view_cleanup_pending")
    } else if state == OPENING {
        Some("component.view_already_open")
    } else {
        None
    }
}

impl ComponentProjectionOwner {
    pub fn new(client: RemoteClient) -> Self {
        Self {
            client,
            generation: Arc::new(AtomicU64::new(1)),
            ports: Arc::new(Mutex::new(BTreeMap::new())),
            retirement: Arc::new(Mutex::new(())),
            closing: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn enter_retirement(&self) -> Result<MutexGuard<'_, ()>, &'static str> {
        self.retirement.try_lock().map_err(try_lock_error)
    }

    // Called before scheduling worker/UI work. Capacity is a local view budget, not a Host instance quota.
    pub fn begin_open(
        &self,
        selection: &SourceSelection,
        request: OpenRequest,
        catalog: BundledCatalog,
    ) -> Result<OpenWork, ClientError> {
        if !bounded_id(&request.component_id)
            || !bounded_id(&request.component_version)
            || request.view_id.as_ref().is_some_and(|id| !bounded_id(id))
            || request
                .viewport_style_id
                .as_ref()
                .is_some_and(|id| !bounded_id(id))
        {
            return Err("component.port_request_invalid".into());
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(seed) = &request.canonical_file_media_seed {
            seed.validate()?;
        }
        let _gate = self.enter_retirement()?;
        if self.closing.load(Ordering::Acquire) { return Err("client.stopped".into()); }
        let work = self.client.admit()?;
        let scope = self.client.selected_scope(selection)?;
        let mut ports = self.ports.try_lock().map_err(try_lock_error)?;
        ports.retain(|_, slot| !slot.releasable());
        for slot in ports.values() {
            if !slot.same_owner_component(&scope, &request) {
                continue;
            }
            // A changed selection or retired realm never rebinds an uncertain original operation.
            if let Some(error) =
                existing_slot_error(slot.state.load(Ordering::Acquire), slot.unresolved())
            {
                return Err(error.into());
            }
        }
        if ports.len() >= MAX_VIEWS {
            return Err("component.view_capacity_reached".into());
        }
        let generation = self.generation.load(Ordering::Acquire);
        let id = random_hex::<16>()?;
        let slot = Arc::new(ViewSlot {
            id: id.clone(),
            scope,
            request,
            generation,
            state: AtomicU8::new(OPENING),
            inflight: AtomicBool::new(true),
            open_finished: (Mutex::new(()), Condvar::new()),
            ui_dropped: AtomicBool::new(false),
            ui_created: AtomicBool::new(false),
            has_intent: AtomicBool::new(false),
            complete: AtomicBool::new(false),
            route: OnceLock::new(),
            instance: OnceLock::new(),
            close: Default::default(),
            port: OnceLock::new(),
            progress: Mutex::new(OpenProgress::default()),
        });
        ports.insert(id, slot.clone());
        Ok(OpenWork {
            owner: self.clone(),
            slot,
            catalog,
            _work: work,
        })
    }

    pub fn get(&self, id: &str) -> Result<Arc<PortLease>, &'static str> {
        let slot = self
            .ports
            .try_lock()
            .map_err(try_lock_error)?
            .get(id)
            .cloned()
            .ok_or("component.port_unavailable")?;
        if slot.state.load(Ordering::Acquire) != READY {
            return Err("remote.request_context_changed");
        }
        let port = slot
            .port
            .get()
            .cloned()
            .ok_or("component.port_unavailable")?;
        if !port.try_current()? {
            return Err("remote.request_context_changed");
        }
        Ok(port)
    }

    pub fn retire(&self, id: &str) -> Result<(), &'static str> {
        let ports = self.ports.try_lock().map_err(try_lock_error)?;
        if let Some(slot) = ports.get(id) {
            slot.retire();
        }
        Ok(())
    }

    // UI removal and the original Host Close are distinct facts.
    pub fn complete_drop(&self, ids: &[String]) -> Result<(), &'static str> {
        let mut ports = self.ports.try_lock().map_err(try_lock_error)?;
        for id in ids {
            if let Some(slot) = ports.get(id) {
                if slot.state.load(Ordering::Acquire) != RETIRED {
                    return Err("component.port_unavailable");
                }
                slot.ui_dropped.store(true, Ordering::Release);
                if slot.releasable() {
                    ports.remove(id);
                }
            }
        }
        Ok(())
    }

    pub fn close_retired(&self, ids: &[String]) -> Result<(), ClientError> {
        self.close_retired_until(ids, None)
    }

    pub fn close_retired_until(&self, ids: &[String], deadline: Option<Instant>) -> Result<(), ClientError> {
        if ids.len() > MAX_VIEWS { return Err("component.port_request_invalid".into()); }
        let mut slots: Vec<_> = {
            let ports = self.ports.try_lock().map_err(try_lock_error)?;
            ids.iter().filter_map(|id| ports.get(id).cloned()).collect()
        };
        // A stuck Open cannot consume the budget before already-known views.
        slots.sort_by_key(|slot| slot.inflight.load(Ordering::Acquire));
        let mut first_error = None;
        for slot in &slots {
            if slot.state.load(Ordering::Acquire) != RETIRED
                || !slot.ui_dropped.load(Ordering::Acquire)
            {
                first_error.get_or_insert_with(|| ClientError::from("component.view_cleanup_pending"));
                continue;
            }
            if let Err(error) = slot.wait_for_original_open(deadline) {
                first_error.get_or_insert(error);
                continue;
            }
            if deadline.is_none() && let Some(port) = slot.port.get() {
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                if let Err(error) = port.media_sources.cleanup_retired(None) {
                    first_error.get_or_insert(error);
                }
            }
            if let (Some(route), Some(instance)) = (slot.route.get(), slot.instance.get()) {
                if let Err(error) = slot.close.close(route, &instance.instance_id, deadline) {
                    first_error.get_or_insert(error);
                }
            } else if slot.unresolved() {
                first_error.get_or_insert_with(|| ClientError::from("component.view_cleanup_pending"));
            }
        }
        if deadline.is_none() {
            let mut ports = self.ports.try_lock().map_err(try_lock_error)?;
            for slot in slots {
                if slot.releasable() {
                    ports.remove(&slot.id);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub fn retire_matching(&self, epoch: &str, scope: Option<&Scope>) -> Result<Vec<String>, &'static str> {
        let ports = self.ports.try_lock().map_err(try_lock_error)?;
        Ok(ports.values().filter(|slot| slot.scope.epoch == epoch && scope.is_none_or(|scope|
            slot.scope.workspace_id == scope.workspace_id && slot.scope.source_revision == scope.source_revision))
            .map(|slot| { slot.retire(); slot.id.clone() }).collect())
    }

    pub fn retire_stale(&self) -> Result<Vec<String>, &'static str> {
        let slots: Vec<_> = self
            .ports
            .try_lock()
            .map_err(try_lock_error)?
            .values()
            .cloned()
            .collect();
        let mut ids = Vec::new();
        for slot in slots {
            let stale = slot.generation != self.generation.load(Ordering::Acquire)
                || slot.state.load(Ordering::Acquire) == RETIRED
                || if let Some(port) = slot.port.get() {
                    !port.is_current()
                } else {
                    self.client.check(&slot.scope).is_err()
                };
            if stale {
                slot.retire();
                ids.push(slot.id.clone());
            }
        }
        Ok(ids)
    }

    // Retire admission before destroying any UI or replacing its native identity/source context.
    pub fn retire_all(&self, terminal: bool) -> Result<Vec<String>, &'static str> {
        if terminal { self.closing.store(true, Ordering::Release); }
        self.generation.fetch_add(1, Ordering::AcqRel);
        let ports = self.ports.try_lock().map_err(try_lock_error)?;
        for slot in ports.values() {
            slot.retire();
        }
        Ok(ports.keys().cloned().collect())
    }
}

pub(crate) struct OpenWork {
    owner: ComponentProjectionOwner,
    slot: Arc<ViewSlot>,
    catalog: BundledCatalog,
    _work: NativeWork,
}

impl OpenWork {
    pub fn id(&self) -> &str { &self.slot.id }

    pub fn ui_created(&self) {
        self.slot.ui_created.store(true, Ordering::Release);
    }

    fn current(&self) -> Result<(), ClientError> {
        if self.owner.generation.load(Ordering::Acquire) != self.slot.generation
            || self.slot.state.load(Ordering::Acquire) == RETIRED
        {
            return Err("remote.request_context_changed".into());
        }
        self.owner
            .client
            .check(&self.slot.scope)
            .map_err(Into::into)
    }

    pub fn execute(&mut self) -> Result<Arc<PortLease>, ClientError> {
        self.execute_inner().map_err(|error| {
            if self.slot.unresolved() {
                "remote.mutation_outcome_unknown".into()
            } else {
                error
            }
        })
    }

    fn execute_inner(&mut self) -> Result<Arc<PortLease>, ClientError> {
        self.current()?;
        let route = Arc::new(Route::new(
            self.owner.client.clone(),
            self.slot.scope.clone(),
            self.slot.request.component_id.clone(),
            self.slot.request.component_version.clone(),
        )?);
        self.slot
            .route
            .set(route.clone())
            .map_err(|_| "component.port_unavailable")?;
        let catalog: ComponentCatalogSnapshot = route.invoke("component.catalog", None)?;
        catalog
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        let summary = catalog
            .components
            .iter()
            .find(|component| {
                component.component_id == route.component_id
                    && component.component_version == route.version
                    && component.enabled
                    && component.service_mode == ComponentServiceMode::WorkspaceService
            })
            .ok_or("remote.component_unavailable")?;
        let view = self
            .slot
            .request
            .view_id
            .as_ref()
            .unwrap_or(&summary.default_view_id);
        let style = self
            .slot
            .request
            .viewport_style_id
            .as_ref()
            .unwrap_or(&summary.default_viewport_style_id);
        if !summary.view_ids.contains(view)
            || !summary.viewport_styles.iter().any(|entry| {
                entry.viewport_style_id == *style && entry.supported_view_ids.contains(view)
            })
            || !self
                .catalog
                .supports(&route.component_id, &route.version, view, style)
        {
            return Err("component.renderer_unsupported".into());
        }
        self.current()?;
        let create = route.prepare(
            "component.instance_create",
            Some(serde_json::json!({
            "catalog":catalog.catalog,"component_id":route.component_id})),
        )?;
        {
            let mut progress = self
                .slot
                .progress
                .lock()
                .map_err(|_| "component.port_unavailable")?;
            progress.create = Some(create.clone());
            progress.view = view.clone();
            progress.style = style.clone();
        }
        // No automatic replay. The precise original request remains in this slot on every uncertain path.
        let created: ComponentInstanceCreateResult = route.invoke_prepared_until(&create, None, || {
            self.current()?;
            self.slot.has_intent.store(true, Ordering::Release);
            Ok(())
        }).inspect_err(|error| {
            if transport::create_was_refused(error) {
                self.slot.has_intent.store(false, Ordering::Release);
            }
        })?;
        created
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        let Some(instance) = created.instance else {
            // Validation above makes this the explicit no-instance dependency result.
            self.slot.has_intent.store(false, Ordering::Release);
            return Err("remote.component_unavailable".into());
        };
        if instance.component_id != route.component_id
            || instance.component_version != route.version
            || instance.person_id != route.session.person_id
            || instance.workspace_id != route.scope.workspace_id
            || instance.desktop_session_id != route.nonce
        {
            return Err("remote.capability_response_binding_invalid".into());
        }
        self.slot.instance.set(instance.clone()).map_err(|_| "component.port_unavailable")?;
        if instance.state != ComponentInstanceState::Active { return Err("remote.component_unavailable".into()); }
        self.current()?;
        let activate = route.prepare(
            "component.view_activate",
            Some(serde_json::json!({
            "instance_id":instance.instance_id,"view_id":view,"logical_desktop_id":"desktop.remote",
            "viewport_style_id":style,"expected_instance_revision":instance.revision})),
        )?;
        self.slot
            .progress
            .lock()
            .map_err(|_| "component.port_unavailable")?
            .activate = Some(activate.clone());
        let binding: ComponentViewBinding = route.invoke_prepared(&activate)?;
        binding
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        if binding.state != ComponentViewBindingState::Active
            || binding.instance_id != instance.instance_id
            || binding.component_id != instance.component_id
            || binding.component_version != instance.component_version
            || binding.desktop_session_id != route.nonce
            || binding.logical_desktop_id != "desktop.remote"
            || binding.view_id != *view
            || binding.viewport_style_id != *style
        {
            return Err("remote.capability_response_binding_invalid".into());
        }
        self.catalog.resolve(&binding)?;
        self.slot
            .progress
            .lock()
            .map_err(|_| "component.port_unavailable")?
            .binding = Some(binding.clone());
        self.current()?;
        let port = Arc::new(PortLease::new(
            self.slot.id.clone(),
            instance,
            binding,
            route,
            self.owner.generation.clone(),
            self.slot.generation,
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            self.slot.request.canonical_file_media_seed.clone(),
        ));
        self.slot
            .port
            .set(port.clone())
            .map_err(|_| "component.port_unavailable")?;
        if self
            .slot
            .state
            .compare_exchange(OPENING, READY, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
            || self.owner.generation.load(Ordering::Acquire) != self.slot.generation
        {
            port.retire();
            return Err("remote.request_context_changed".into());
        }
        self.slot.complete.store(true, Ordering::Release);
        Ok(port)
    }
}

impl Drop for OpenWork {
    fn drop(&mut self) {
        if !self.slot.ui_created.load(Ordering::Acquire) {
            self.slot.ui_dropped.store(true, Ordering::Release);
        }
        if self.slot.unresolved() {
            let _ = self.slot.state.compare_exchange(
                OPENING,
                UNCERTAIN,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        } else if !self.slot.ui_created.load(Ordering::Acquire) {
            self.slot.retire();
        }
        {
            let _guard = self.slot.open_finished.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            self.slot.inflight.store(false, Ordering::Release);
            self.slot.open_finished.1.notify_all();
        }
        if self.slot.releasable()
            && let Ok(mut ports) = self.owner.ports.try_lock()
        {
            ports.remove(&self.slot.id);
        }
    }
}
