//! Local-owner desktop entry for the database and knowledge workspaces.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, Webview};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen::DesktopBeichenState;
use crate::ipc;
use crate::mode::DesktopModeState;

#[path = "resource_index_worker.rs"]
mod worker;
use worker::DatabaseWorker;

pub(crate) const OWNER_UNAVAILABLE: &str = "resource.index_workspace.owner_scope_unavailable";
pub(crate) const INVALID_REQUEST: &str = "resource.index_workspace.request_invalid";
pub(crate) const WORKER_UNAVAILABLE: &str = "resource.index_workspace.worker_unavailable";
const WORKSPACE_BUSY: &str = "resource.index_workspace.busy";
const LOCAL_OWNER_SURFACE: &str = "resource.index_workspace.local_owner_surface_required";
const COMMAND_WAIT: Duration = Duration::from_secs(20);
const KNOWLEDGE_MATERIAL_WAIT: Duration = Duration::from_secs(10);
const KNOWLEDGE_OBSERVE_WAIT: Duration = Duration::from_secs(3);
const STARTUP_ADMISSION_BACKOFF: [Duration; 5] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
];

#[derive(Clone, Copy)]
enum DatabaseAccess {
    Existing,
    Start,
    Connect,
}

impl DatabaseAccess {
    fn admission_backoff(self) -> Option<&'static [Duration]> {
        match self {
            Self::Existing => None,
            Self::Start => Some(&[]),
            Self::Connect => Some(&STARTUP_ADMISSION_BACKOFF),
        }
    }
}

#[derive(Default)]
pub(crate) struct DesktopResourceIndexState {
    database: Mutex<Option<Arc<DatabaseWorker>>>,
    startup: Mutex<()>,
    generation: AtomicU64,
    stopping: AtomicBool,
}

impl DesktopResourceIndexState {
    fn permits_generation(&self, generation: u64) -> bool {
        !self.stopping.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
    }

    fn database(
        &self,
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        access: DatabaseAccess,
    ) -> Result<Arc<DatabaseWorker>, &'static str> {
        require_owner(app, scope)?;
        let generation = self.generation.load(Ordering::Acquire);
        if !self.permits_generation(generation) {
            return Err(WORKER_UNAVAILABLE);
        }
        if let Some(worker) = self
            .database
            .lock()
            .map_err(|_| WORKER_UNAVAILABLE)?
            .as_ref()
            .filter(|worker| worker.matches(scope) && worker.is_live())
        {
            return Ok(Arc::clone(worker));
        }
        let Some(admission_backoff) = access.admission_backoff() else {
            return Err(WORKER_UNAVAILABLE);
        };
        let _startup = self.startup.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => WORKSPACE_BUSY,
            std::sync::TryLockError::Poisoned(_) => WORKER_UNAVAILABLE,
        })?;
        let previous = {
            let mut slot = self.database.lock().map_err(|_| WORKER_UNAVAILABLE)?;
            if !self.permits_generation(generation) {
                return Err(WORKER_UNAVAILABLE);
            }
            if let Some(worker) = slot
                .as_ref()
                .filter(|worker| worker.matches(scope) && worker.is_live())
            {
                return Ok(Arc::clone(worker));
            }
            slot.take()
        };
        if let Some(previous) = previous {
            previous.stop();
        }
        // Logout does not wait on process startup. A late reply cannot install a stale worker.
        let worker = DatabaseWorker::start(app, scope.clone(), generation, admission_backoff)?;
        let mut slot = self.database.lock().map_err(|_| WORKER_UNAVAILABLE)?;
        if !self.permits_generation(generation) || !worker.is_live() {
            drop(slot);
            worker.stop();
            return Err(WORKER_UNAVAILABLE);
        }
        *slot = Some(Arc::clone(&worker));
        Ok(worker)
    }

    pub(crate) fn warm_owner(
        &self,
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        self.database(app, scope, DatabaseAccess::Connect)
            .map(|_| ())
    }

    pub(crate) fn reset_owner(&self) {
        let old = self.database.lock().ok().and_then(|mut slot| {
            self.generation.fetch_add(1, Ordering::AcqRel);
            slot.take()
        });
        if let Some(worker) = old {
            worker.stop();
        }
    }

    pub(crate) fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        self.reset_owner();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceIndexCommand {
    command: String,
    args: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Database { mutation: bool },
    DatabaseReconnect,
    Knowledge(&'static str),
}

fn route(command: &str) -> Result<Route, &'static str> {
    let mutation = match command {
        "database_status"
        | "database_slices"
        | "database_slice_content"
        | "database_slice_image"
        | "database_collections"
        | "database_collection_detail"
        | "database_collection_search"
        | "database_collection_search_page"
        | "database_settings_load"
        | "database_settings_framework" => false,
        "database_bind"
        | "database_enqueue"
        | "database_cancel"
        | "database_reconcile"
        | "database_collection_create"
        | "database_collection_members"
        | "database_settings_save" => true,
        "database_reconnect" => return Ok(Route::DatabaseReconnect),
        "knowledge_workspace_load" => return Ok(Route::Knowledge("workspace_load")),
        "knowledge_entries" => return Ok(Route::Knowledge("entries")),
        "knowledge_learning_start" => return Ok(Route::Knowledge("learning_start")),
        "knowledge_internalize_start" => return Ok(Route::Knowledge("internalize_start")),
        "knowledge_settings_load" => return Ok(Route::Knowledge("settings_load")),
        "knowledge_settings_save" => return Ok(Route::Knowledge("settings_save")),
        "knowledge_settings_framework" => return Ok(Route::Knowledge("settings_framework")),
        _ => return Err(INVALID_REQUEST),
    };
    Ok(Route::Database { mutation })
}

pub(crate) fn require_owner(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<(), &'static str> {
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)
        .map_err(|_| OWNER_UNAVAILABLE)?;
    if !app
        .state::<DesktopModeState>()
        .personal_beichen_available()?
    {
        return Err(OWNER_UNAVAILABLE);
    }
    Ok(())
}

fn require_local_surface(caller: &Webview) -> Result<(), &'static str> {
    crate::standard_tasks::require_local_owner_webview(caller, LOCAL_OWNER_SURFACE)
        .map_err(|_| LOCAL_OWNER_SURFACE)
}

pub(crate) fn prepare_knowledge_material(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    args: Value,
) -> Result<Value, String> {
    app.state::<DesktopResourceIndexState>()
        .database(app, scope, DatabaseAccess::Start)?
        .command(
            "knowledge_prepare_document",
            args,
            true,
            KNOWLEDGE_MATERIAL_WAIT,
        )
}

pub(crate) fn read_knowledge_material(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    args: Value,
) -> Result<Value, String> {
    app.state::<DesktopResourceIndexState>()
        .database(app, scope, DatabaseAccess::Existing)?
        .command(
            "knowledge_read_document",
            args,
            false,
            KNOWLEDGE_MATERIAL_WAIT,
        )
}

pub(crate) fn observe_knowledge_materials(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<Value, String> {
    app.state::<DesktopResourceIndexState>()
        .database(app, scope, DatabaseAccess::Existing)?
        .command(
            "knowledge_local_items",
            serde_json::json!({}),
            false,
            KNOWLEDGE_OBSERVE_WAIT,
        )
}

pub(crate) fn read_knowledge_resource_catalog(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
) -> Result<Value, &'static str> {
    require_owner(app, scope)?;
    let owner = &scope.native.owner_person_id;
    let manager = app.state::<crate::resource_manager::DesktopResourceManagerState>();
    if manager.authenticated_resource_workspace_id(owner)? != scope.native.personal_workspace_id {
        return Err(OWNER_UNAVAILABLE);
    }
    let fence = manager
        .capture_epoch_fence(owner.clone())
        .map_err(|_| OWNER_UNAVAILABLE)?;
    let store = crate::authenticated_resource_store_if_ready(app, owner)?;
    crate::resource_index_sources::ResourceIndexSources::default().dispatch(
        &store,
        owner,
        scope.profile.paths().personal_workspace_directory(),
        "catalog",
        serde_json::json!({}),
        &|| {
            require_owner(app, scope)?;
            manager
                .ensure_epoch_fence(&fence)
                .map_err(|_| OWNER_UNAVAILABLE)
        },
    )
}

#[tauri::command]
pub(crate) async fn resource_manager_index_command(
    caller: Webview,
    request: ResourceIndexCommand,
) -> Result<Value, String> {
    require_local_surface(&caller)?;
    let route = route(&request.command)?;
    if !request.args.is_object() {
        return Err(INVALID_REQUEST.into());
    }
    let app = caller.app_handle().clone();
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let worker_app = app.clone();
    let worker_scope = scope.clone();
    let worker_caller = caller.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        require_local_surface(&worker_caller)?;
        require_owner(&worker_app, &worker_scope)?;
        match route {
            Route::Database { mutation } => worker_app
                .state::<DesktopResourceIndexState>()
                .database(
                    &worker_app,
                    &worker_scope,
                    if mutation {
                        DatabaseAccess::Start
                    } else {
                        DatabaseAccess::Existing
                    },
                )?
                .command(&request.command, request.args, mutation, COMMAND_WAIT),
            Route::DatabaseReconnect => {
                if !request
                    .args
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)
                {
                    return Err(INVALID_REQUEST.into());
                }
                worker_app
                    .state::<DesktopResourceIndexState>()
                    .database(&worker_app, &worker_scope, DatabaseAccess::Connect)?
                    .require_current()?;
                Ok(serde_json::json!({"connected": true}))
            }
            Route::Knowledge(action) => {
                let trace = ipc::fresh_trace()?;
                worker_app
                    .state::<DesktopBeichenState>()
                    .resource_knowledge_request(
                        &worker_app,
                        &worker_scope,
                        action,
                        request.args,
                        &trace,
                    )
            }
        }
    })
    .await
    .map_err(|_| WORKER_UNAVAILABLE)?;
    require_local_surface(&caller)?;
    require_owner(&app, &scope)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_warmup_and_explicit_reconnect_wait_for_store_admission() {
        assert_eq!(DatabaseAccess::Existing.admission_backoff(), None);
        assert_eq!(DatabaseAccess::Start.admission_backoff(), Some(&[][..]));
        assert_eq!(
            DatabaseAccess::Connect.admission_backoff(),
            Some(STARTUP_ADMISSION_BACKOFF.as_slice())
        );
    }

    #[test]
    fn webview_route_does_not_expose_internal_database_or_knowledge_calls() {
        for command in [
            "catalog",
            "stage_source_begin",
            "stage_source_poll",
            "publish_index",
            "read_publication",
            "read_image",
            "ocr_task",
            "database_slice_task",
            "database_slice_tool",
            "knowledge_prepare_document",
            "knowledge_read_document",
            "knowledge_local_items",
            "knowledge_release",
            "shell_database_status",
            "xingshi.knowledge.write",
        ] {
            assert_eq!(route(command), Err(INVALID_REQUEST));
        }
        assert_eq!(
            route("database_status"),
            Ok(Route::Database { mutation: false })
        );
        assert_eq!(
            route("database_slice_image"),
            Ok(Route::Database { mutation: false })
        );
        assert_eq!(
            route("database_enqueue"),
            Ok(Route::Database { mutation: true })
        );
        assert_eq!(route("database_reconnect"), Ok(Route::DatabaseReconnect));
        assert_eq!(
            route("knowledge_learning_start"),
            Ok(Route::Knowledge("learning_start"))
        );
    }

    #[test]
    fn owner_reset_revokes_an_in_flight_worker_start() {
        let state = DesktopResourceIndexState::default();
        let initial = state.generation.load(Ordering::Acquire);
        assert!(state.permits_generation(initial));
        let _startup = state.startup.lock().unwrap();
        state.reset_owner();
        assert!(!state.permits_generation(initial));
        let next = state.generation.load(Ordering::Acquire);
        assert!(state.permits_generation(next));
        state.shutdown();
        assert!(!state.permits_generation(next));
        assert!(!state.permits_generation(state.generation.load(Ordering::Acquire)));
    }
}
