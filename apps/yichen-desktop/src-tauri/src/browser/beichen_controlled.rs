use super::*;
use crate::browser_service::network::BrowserNavigationGrant;

pub(crate) const BEICHEN_BROWSER_INSTANCE_PREFIX: &str = "beichen-browser-";
pub(crate) const MAX_BEICHEN_BROWSER_INSTANCES: usize = 3;
const MAX_PERSONAL_BROWSER_INSTANCES: usize = 128;

pub(crate) fn is_beichen_browser_instance_id(instance_id: &str) -> bool {
    instance_id.starts_with(BEICHEN_BROWSER_INSTANCE_PREFIX)
}

impl DesktopBrowserState {
    pub(crate) fn register_beichen_surface(
        &self,
        app: &AppHandle,
        instance_id: &str,
        profile_directory: &std::path::Path,
        destination: &str,
        grant: Arc<Mutex<BrowserNavigationGrant>>,
    ) -> Result<(), &'static str> {
        let context = authenticated_browser_context(&app.state::<DesktopIdentityState>())?
            .ok_or("browser.authentication_required")?;
        if context.profile_directory != profile_directory
            || !is_beichen_browser_instance_id(instance_id)
        {
            return Err("browser.controlled_owner_mismatch");
        }
        let now = ipc::unix_time_ms()?;
        let snapshot = self.with_scope(context, |state| {
            state.register_controlled(instance_id, destination, grant, now)?;
            Ok::<_, &'static str>(state.snapshot())
        })??;
        emit_runtime_snapshot(app, snapshot);
        Ok(())
    }

    // Only the BrowserService physical-close confirmation may remove this
    // projection. Closing a local window never releases a service slot.
    pub(crate) fn forget_beichen_surface(
        &self,
        app: &AppHandle,
        instance_id: &str,
        profile_directory: &std::path::Path,
    ) -> Result<(), &'static str> {
        let snapshot = {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref().is_none_or(|owner| owner.profile_directory != profile_directory) {
                return Ok(());
            }
            if !state.instances.get(instance_id).is_some_and(BrowserInstanceSnapshot::is_beichen_controlled) {
                return Ok(());
            }
            state.instances.remove(instance_id);
            state.controlled_navigation_grants.remove(instance_id);
            state.surface_sessions.remove(instance_id);
            state.surface_presentations.remove(instance_id);
            state.execution_controls.remove(instance_id);
            state.blocked_popups.retain(|notice| notice.browser_instance_id != instance_id);
            state.snapshot()
        };
        emit_runtime_snapshot(app, snapshot);
        Ok(())
    }

    pub(super) fn require_controlled_destination(&self, instance_id: &str, destination: &str) -> Result<(), &'static str> {
        if !is_beichen_browser_instance_id(instance_id) {
            return Ok(());
        }
        let grant = self.inner.lock().map_err(|_| "browser.state_unavailable")?
            .controlled_navigation_grants.get(instance_id).cloned()
            .ok_or("browser.controlled_instance_expired")?;
        let destination = destination.parse::<Url>().map_err(|_| "browser.navigation_failed")?;
        grant.lock().map_err(|_| "browser.state_unavailable")?
            .validate_navigation(&destination).map_err(|_| "browser.controlled_navigation_denied")
    }
}

impl BrowserRuntimeState {
    pub(super) fn personal_instance_count(&self) -> usize {
        self.instances.values().filter(|instance| !instance.is_beichen_controlled()).count()
    }

    pub(super) fn require_personal_capacity(&self) -> Result<(), &'static str> {
        if self.personal_instance_count() >= MAX_PERSONAL_BROWSER_INSTANCES {
            Err("browser.instance_limit_reached")
        } else {
            Ok(())
        }
    }

    pub(super) fn register_controlled(
        &mut self,
        instance_id: &str,
        destination: &str,
        grant: Arc<Mutex<BrowserNavigationGrant>>,
        now: u64,
    ) -> Result<(), &'static str> {
        if !is_beichen_browser_instance_id(instance_id) || self.instances.contains_key(instance_id) {
            return Err("browser.controlled_instance_invalid");
        }
        if self.instances.values().filter(|instance| instance.is_beichen_controlled()).count() >= MAX_BEICHEN_BROWSER_INSTANCES {
            return Err("browser.controlled_instance_limit_reached");
        }
        self.instances.insert(instance_id.to_owned(), BrowserInstanceSnapshot {
            browser_instance_id: instance_id.to_owned(),
            beichen_controlled: Some(true),
            title: title_from_url(destination),
            current_url: Some(destination.to_owned()),
            last_successful_url: None,
            navigation_state: BrowserNavigationState::Ready,
            execution_state: BrowserExecutionState::Running,
            created_at_unix_ms: now,
            last_used_at_unix_ms: now,
        });
        self.controlled_navigation_grants.insert(instance_id.to_owned(), grant);
        self.execution_controls.insert(instance_id.to_owned(), BrowserExecutionControl {
            generation: 0,
            desired_running: true,
        });
        Ok(())
    }

    pub(super) fn detach_controlled_view(&mut self, instance_id: &str) -> bool {
        if !self.instances.get(instance_id).is_some_and(BrowserInstanceSnapshot::is_beichen_controlled) {
            return false;
        }
        self.surface_sessions.remove(instance_id);
        self.surface_presentations.remove(instance_id);
        if let Some(control) = self.execution_controls.get_mut(instance_id) {
            control.generation = control.generation.saturating_add(1);
            control.desired_running = true;
        }
        true
    }
}
