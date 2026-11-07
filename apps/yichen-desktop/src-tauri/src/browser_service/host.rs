mod action_ops;
mod control_ops;
mod evidence_ops;
mod local_controlled;
mod mapping;
mod operation;
mod page_ops;
mod recipe_result;
mod recipe_runner;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::AppHandle;

use crate::auth::DesktopIdentityState;
use crate::ipc;
use crate::mode::DesktopModeState;

use super::admission::{
    BrowserServiceAdmissionIssuer, BrowserServiceAuthenticatedCaller, BrowserServiceCommandSlice,
    BrowserServiceHostAuthorization,
};
use super::artifacts::BrowserArtifactStore;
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
}

#[derive(Default)]
struct HostState {
    runtime: Option<Arc<PersonRuntime>>,
}

pub(crate) struct PersonRuntime {
    pub(super) person_id: String,
    pub(super) device_id: String,
    pub(super) surfaces: BrowserAutomationSurfaces,
    pub(super) sessions: BrowserServiceSessions,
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
            let same_owner =
                previous.person_id == owner.person_id && previous.device_id == owner.device_id;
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
    fn open(owner: AuthenticatedBrowserOwner) -> Result<Self, HostAccessFailure> {
        let policies = BrowserSitePolicyStore::open(&owner.person_root)
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let service_root = owner.person_root.join("browser-service");
        let operations = BrowserOperationStore::new(service_root.clone())
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        operations
            .recover_running(
                ipc::unix_time_ms().map_err(|_| HostAccessFailure::BackendUnavailable)?,
            )
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let artifacts = BrowserArtifactStore::new(service_root.join("artifacts"))
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let recipes = ManagedRecipeStore::open(&service_root)
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let process_nonce =
            ipc::random_hex(12).map_err(|_| HostAccessFailure::BackendUnavailable)?;
        let sessions = BrowserServiceSessions::new(process_nonce)
            .map_err(|_| HostAccessFailure::BackendUnavailable)?;
        Ok(Self {
            person_id: owner.person_id,
            device_id: owner.device_id,
            surfaces: BrowserAutomationSurfaces::new(owner.profile_directory),
            sessions,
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

struct AuthenticatedBrowserOwner {
    person_id: String,
    device_id: String,
    person_root: PathBuf,
    profile_directory: PathBuf,
}

fn authenticated_browser_owner(
    identity: &DesktopIdentityState,
) -> Result<Option<AuthenticatedBrowserOwner>, HostAccessFailure> {
    let browser_context = identity
        .authenticated_browser_context()
        .map_err(|_| HostAccessFailure::BackendUnavailable)?;
    let profile = identity
        .authenticated_browser_profile_directory()
        .map_err(|_| HostAccessFailure::BackendUnavailable)?;
    match (browser_context, profile) {
        (None, None) => Ok(None),
        (Some((person_id, device_id)), Some((profile_person_id, profile_directory)))
            if person_id == profile_person_id =>
        {
            let person_root = trusted_profile_parent(&profile_directory)?;
            Ok(Some(AuthenticatedBrowserOwner {
                person_id,
                device_id,
                person_root,
                profile_directory,
            }))
        }
        _ => Err(HostAccessFailure::BackendUnavailable),
    }
}

fn trusted_profile_parent(profile_directory: &Path) -> Result<PathBuf, HostAccessFailure> {
    let metadata = fs::symlink_metadata(profile_directory)
        .map_err(|_| HostAccessFailure::BackendUnavailable)?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || profile_directory
            .file_name()
            .and_then(|value| value.to_str())
            != Some("browser-profile")
    {
        return Err(HostAccessFailure::BackendUnavailable);
    }
    let canonical_profile =
        fs::canonicalize(profile_directory).map_err(|_| HostAccessFailure::BackendUnavailable)?;
    let parent = canonical_profile
        .parent()
        .ok_or(HostAccessFailure::BackendUnavailable)?
        .to_path_buf();
    let parent_metadata =
        fs::symlink_metadata(&parent).map_err(|_| HostAccessFailure::BackendUnavailable)?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(HostAccessFailure::BackendUnavailable);
    }
    Ok(parent)
}
