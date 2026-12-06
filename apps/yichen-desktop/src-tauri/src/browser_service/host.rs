mod action_ops;
mod control_ops;
mod evidence_ops;
mod local_controlled;
mod mapping;
mod operation;
pub(super) mod page_ops;
mod recipe_result;
mod recipe_runner;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::AppHandle;

use crate::auth::DesktopIdentityState;
use crate::browser::open_diagnostics::{BrowserOpenCaller, BrowserOpenDiagnostics, BrowserOpenStage};
use crate::browser::{BrowserContext, storage};
use crate::ipc;
use crate::mode::DesktopModeState;

use super::admission::{
    BrowserServiceAdmissionIssuer, BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice,
    BrowserServiceHostAuthorization,
};
use super::artifacts::BrowserArtifactStore;
use super::conversation_delivery::ConversationPageOffers;
use super::conversation_scope::{
    ConversationBrowserActivity, ConversationBrowserCall, ConversationBrowserScope,
};
use super::operation_store::BrowserOperationStore;
use super::recipes::{ManagedRecipeSnapshot, ManagedRecipeStore};
use super::sessions::BrowserServiceSessions;
use super::settings::{BrowserSitePolicy, BrowserSitePolicySnapshot, BrowserSitePolicyStore};
use super::surface::BrowserAutomationSurfaces;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostAccessFailure {
    AuthenticationRequired,
    UserAuthorizationRequired,
    BackendUnavailable,
}

#[derive(Default)]
pub(crate) struct BrowserServiceHost {
    state: Mutex<HostState>,
    pub(super) conversation_activity: ConversationBrowserActivity,
}

#[derive(Default)]
struct HostState {
    runtime: Option<Arc<PersonRuntime>>,
}

pub(crate) struct PersonRuntime {
    _service_directory: storage::BrowserDirectory,
    pub(super) surfaces: BrowserAutomationSurfaces,
    pub(super) sessions: BrowserServiceSessions,
    pub(super) page_offers: ConversationPageOffers,
    pub(crate) artifacts: BrowserArtifactStore,
    pub(super) operations: BrowserOperationStore,
    pub(super) policies: BrowserSitePolicyStore,
    pub(super) recipes: ManagedRecipeStore,
    pub(super) admission: BrowserServiceAdmissionIssuer,
    activity: operation::OperationRegistry,
    cleanup_worker_started: AtomicBool,
}

const CLEANUP_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);

impl BrowserServiceHost {
    pub(crate) fn begin_conversation_browser(
        &self,
        scope: &ConversationBrowserScope,
    ) -> Result<ConversationBrowserCall<'_>, &'static str> {
        self.conversation_activity.begin(scope)
    }

    pub(super) fn existing_conversation_runtime(
        &self,
        identity: &DesktopIdentityState,
    ) -> Result<Option<Arc<PersonRuntime>>, &'static str> {
        let owner = identity.authenticated_browser_context()?
            .ok_or("identity.authentication_required")?;
        let state = self.state.lock().map_err(|_| "browser_service.host_unavailable")?;
        Ok(state.runtime.as_ref()
            .filter(|runtime| runtime.surfaces.has_owner(&owner))
            .map(Arc::clone))
    }

    pub(crate) fn admit_caller(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        caller: BrowserServiceAuthenticatedCaller,
        command_slice: BrowserServiceCommandSlice,
    ) -> Result<BrowserServiceHostAuthorization, HostAccessFailure> {
        let runtime = self.current_runtime(identity, mode)?;
        Ok(runtime.admission.issue(caller, command_slice))
    }

    /// Trusted management port for a future settings surface. It is not a
    /// model tool and derives the person exclusively from formal identity.
    pub(crate) fn site_policy_snapshot(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
    ) -> Result<BrowserSitePolicySnapshot, &'static str> {
        self.management_runtime(identity, mode)?.policies.snapshot()
    }

    pub(crate) fn set_site_policy(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        expected_generation: u64,
        origin: &str,
        policy: BrowserSitePolicy,
    ) -> Result<BrowserSitePolicySnapshot, &'static str> {
        self.management_runtime(identity, mode)?
            .policies
            .set_policy(expected_generation, origin, policy)
    }

    pub(crate) fn delete_site_policy(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        expected_generation: u64,
        origin: &str,
    ) -> Result<(bool, BrowserSitePolicySnapshot), &'static str> {
        self.management_runtime(identity, mode)?
            .policies
            .delete_policy(expected_generation, origin)
    }

    /// Trusted management port for complete, validated recipe documents.
    /// Runtime lookup and management share the same person-scoped store.
    #[allow(
        dead_code,
        reason = "Retained trusted recipe-management port; the production management command is not wired."
    )]
    pub(crate) fn managed_recipe_snapshot(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
    ) -> Result<ManagedRecipeSnapshot, &'static str> {
        self.management_runtime(identity, mode)?.recipes.snapshot()
    }

    #[allow(
        dead_code,
        reason = "Retained trusted recipe-management port; the production management command is not wired."
    )]
    pub(crate) fn replace_managed_recipes(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
        expected_content_digest: &str,
        document: &[u8],
    ) -> Result<ManagedRecipeSnapshot, &'static str> {
        self.management_runtime(identity, mode)?
            .recipes
            .replace(expected_content_digest, document)
    }

    /// Revokes BrowserService authority and closes only BrowserService-owned
    /// automation windows. Failed closes remain registered for a later retry.
    pub(crate) fn invalidate(&self, app: &AppHandle) -> Result<(), &'static str> {
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.host_unavailable")?;
        if let Some(runtime) = state.runtime.as_ref().map(Arc::clone) {
            runtime.activity.invalidate();
            let first_close = runtime.surfaces.close_all(app);
            // Retaining this invalidated runtime prevents a second owner from
            // opening while its existing lease and surface obligations are
            // still being settled by the single maintenance loop.
            self.ensure_cleanup_worker(app, &runtime);
            if let Err(error) = first_close {
                if error != "browser_service.surface_cleanup_required"
                    && !runtime.surfaces.cleanup_complete()?
                {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Process-local shutdown/identity-management gate. No lease, profile,
    /// path, process, or backend detail crosses this boundary.
    #[allow(
        dead_code,
        reason = "Retained process-local shutdown and identity cleanup gate; no production caller is wired."
    )]
    pub(crate) fn cleanup_complete(&self) -> Result<bool, &'static str> {
        let state = self
            .state
            .lock()
            .map_err(|_| "browser_service.host_unavailable")?;
        let Some(runtime) = state.runtime.as_ref() else {
            return Ok(true);
        };
        let surfaces_complete = runtime.surfaces.cleanup_complete()?;
        let sessions_complete = runtime
            .sessions
            .cleanup_complete()
            .map_err(|_| "browser_service.host_unavailable")?;
        Ok(surfaces_complete && sessions_complete)
    }

    pub(super) fn ensure_cleanup_worker(&self, app: &AppHandle, runtime: &Arc<PersonRuntime>) {
        if runtime.cleanup_worker_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let app = app.clone();
        let runtime = Arc::downgrade(runtime);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(CLEANUP_MAINTENANCE_INTERVAL).await;
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                match runtime.surfaces.is_closing() {
                    Ok(true) => {
                        let _ = super::navigation::release_all(
                            &app,
                            &runtime.surfaces,
                            &runtime.sessions,
                        )
                        .await;
                        let _ = runtime.surfaces.close_all(&app);
                        let surfaces_complete =
                            runtime.surfaces.cleanup_complete().unwrap_or(false);
                        let sessions_complete =
                            runtime.sessions.cleanup_complete().unwrap_or(false);
                        if surfaces_complete && sessions_complete {
                            if let Ok(now) = ipc::unix_time_ms() {
                                let _ = runtime.operations.recover_running(now);
                            }
                            return;
                        }
                    }
                    Ok(false) => {
                        if let Ok(now) = ipc::unix_time_ms() {
                            let _ = super::navigation::expire(
                                &app,
                                &runtime.surfaces,
                                &runtime.sessions,
                                now,
                            )
                            .await;
                        }
                    }
                    Err(_) => {}
                }
            }
        });
    }

    fn revoke_authority(&self) {
        if let Ok(state) = self.state.lock()
            && let Some(runtime) = state.runtime.as_ref()
        {
            runtime.activity.invalidate();
        }
    }

    fn management_runtime(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
    ) -> Result<Arc<PersonRuntime>, &'static str> {
        self.current_runtime(identity, mode)
            .map_err(|failure| match failure {
                HostAccessFailure::AuthenticationRequired => {
                    "browser_service.management_authentication_required"
                }
                HostAccessFailure::UserAuthorizationRequired => {
                    "browser_service.management_user_authorization_required"
                }
                HostAccessFailure::BackendUnavailable => {
                    "browser_service.management_backend_unavailable"
                }
            })
    }

    pub(crate) fn current_runtime(
        &self,
        identity: &DesktopIdentityState,
        mode: &DesktopModeState,
    ) -> Result<Arc<PersonRuntime>, HostAccessFailure> {
        match mode.personal_browser_available() {
            Ok(true) => {}
            Ok(false) => {
                self.revoke_authority();
                return Err(HostAccessFailure::UserAuthorizationRequired);
            }
            Err(_) => return Err(HostAccessFailure::BackendUnavailable),
        }
        let Some(owner) = authenticated_browser_owner(identity)? else {
            self.revoke_authority();
            return Err(HostAccessFailure::AuthenticationRequired);
        };

        let mut state = self
            .state
            .lock()
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        if let Some(previous) = state.runtime.as_ref() {
            let same_owner = previous.surfaces.has_owner(&owner);
            let closing = previous
                .surfaces
                .is_closing()
                .map_err(|_| HostAccessFailure::BackendUnavailable)?;
            if same_owner && !closing {
                return Ok(Arc::clone(previous));
            }
            previous.activity.invalidate();
            if !previous
                .surfaces
                .cleanup_complete()
                .map_err(|_| HostAccessFailure::BackendUnavailable)?
                || !previous
                    .sessions
                    .cleanup_complete()
                    .map_err(|_| HostAccessFailure::BackendUnavailable)?
            {
                return Err(HostAccessFailure::BackendUnavailable);
            }
            state.runtime = None;
        }
        let runtime = Arc::new(PersonRuntime::open(owner)?);
        state.runtime = Some(Arc::clone(&runtime));
        Ok(runtime)
    }
}

impl PersonRuntime {
    fn open(owner: BrowserContext) -> Result<Self, HostAccessFailure> {
        let diagnostic = BrowserOpenDiagnostics {
            app: None,
            caller: BrowserOpenCaller::BrowserService,
            trace_id: None,
        };
        let service_directory = storage::open_service_storage(&owner).map_err(|error| {
            diagnostic.fail(BrowserOpenStage::ServiceStorage, error);
            HostAccessFailure::BackendUnavailable
        })?;
        let service_root = service_directory.path();
        let policies = BrowserSitePolicyStore::open(service_root)
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let operations = BrowserOperationStore::new(service_root.to_path_buf())
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        operations
            .recover_running(
                ipc::unix_time_ms().map_err(|_| HostAccessFailure::BackendUnavailable)?,
            )
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let artifacts = BrowserArtifactStore::new(service_root.join("artifacts"))
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let recipes = ManagedRecipeStore::open(service_root)
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let process_nonce =
            ipc::random_hex(12).map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let sessions = BrowserServiceSessions::new(process_nonce)
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        Ok(Self {
            _service_directory: service_directory,
            surfaces: BrowserAutomationSurfaces::new(owner),
            sessions,
            page_offers: ConversationPageOffers::default(),
            artifacts,
            operations,
            policies,
            recipes,
            admission: BrowserServiceAdmissionIssuer::default(),
            activity: operation::OperationRegistry::default(),
            cleanup_worker_started: AtomicBool::new(false),
        })
    }
}

fn authenticated_browser_owner(
    identity: &DesktopIdentityState,
) -> Result<Option<BrowserContext>, HostAccessFailure> {
    identity
        .authenticated_browser_context()
        .map_err(|_| HostAccessFailure::BackendUnavailable)
}
