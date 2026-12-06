use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use yichen_contracts::{
    SERVER_HEALTH_SCHEMA_VERSION, ServerControlSnapshot, ServerHealthSnapshot,
    ServerOperationalHealthState, ServerSubsystemHealthState,
};
use yichen_server::ServerHealthObservation;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHealthCacheScope {
    workspace_id: String,
    owner_person_id: String,
    owner_device_id: String,
}

impl ServerHealthCacheScope {
    pub fn new(
        workspace_id: impl Into<String>,
        owner_person_id: impl Into<String>,
        owner_device_id: impl Into<String>,
    ) -> Result<Self, &'static str> {
        let scope = Self {
            workspace_id: workspace_id.into(),
            owner_person_id: owner_person_id.into(),
            owner_device_id: owner_device_id.into(),
        };
        if scope.workspace_id.is_empty()
            || scope.owner_person_id.is_empty()
            || scope.owner_device_id.is_empty()
        {
            return Err("server.health_scope_invalid");
        }
        Ok(scope)
    }
}

#[derive(Default)]
struct DesktopServerHealthInner {
    invalidation_generation: u64,
    scope: Option<ServerHealthCacheScope>,
    latest_health: Option<ServerHealthSnapshot>,
    last_successful_snapshot: Option<ServerControlSnapshot>,
}

/// Process-resident server health state. A single refresh lease prevents duplicate
/// self-checks or recovery attempts, while the cache remains scoped to the authenticated
/// owner and hosted workspace.
#[derive(Default)]
pub struct DesktopServerHealthState {
    refresh_operation: Mutex<()>,
    inner: Mutex<DesktopServerHealthInner>,
}

impl DesktopServerHealthState {
    pub fn refresh_lease(&self) -> Result<MutexGuard<'_, ()>, &'static str> {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match self.refresh_operation.try_lock() {
                Ok(lease) => return Ok(lease),
                Err(TryLockError::Poisoned(_)) => {
                    return Err("server.health_state_unavailable");
                }
                Err(TryLockError::WouldBlock) if Instant::now() >= deadline => {
                    return Err("server.health_check_in_progress");
                }
                Err(TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    pub fn invalidation_generation(&self) -> Result<u64, &'static str> {
        self.inner
            .lock()
            .map(|inner| inner.invalidation_generation)
            .map_err(|_| "server.health_state_unavailable")
    }

    pub fn select_scope(
        &self,
        scope: ServerHealthCacheScope,
        expected_invalidation_generation: u64,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        if inner.invalidation_generation != expected_invalidation_generation {
            return Err("server.health_refresh_invalidated");
        }
        if inner.scope.as_ref() != Some(&scope) {
            *inner = DesktopServerHealthInner {
                invalidation_generation: inner.invalidation_generation,
                scope: Some(scope),
                ..DesktopServerHealthInner::default()
            };
        }
        Ok(())
    }

    pub fn clear(&self) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        let invalidation_generation = inner.invalidation_generation.saturating_add(1);
        *inner = DesktopServerHealthInner {
            invalidation_generation,
            ..DesktopServerHealthInner::default()
        };
        Ok(())
    }

    /// Stores one read-only observation without leasing or executing a recovery action.
    pub fn record_observation(
        &self,
        observation: ServerHealthObservation,
        now_unix_ms: u64,
        expected_invalidation_generation: u64,
    ) -> Result<ServerHealthSnapshot, &'static str> {
        if now_unix_ms == 0 {
            return Err("server.health_state_unavailable");
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        if inner.invalidation_generation != expected_invalidation_generation {
            return Err("server.health_refresh_invalidated");
        }
        let healthy = observation.database_state == ServerSubsystemHealthState::Healthy
            && matches!(
                observation.listener_state,
                ServerSubsystemHealthState::Healthy | ServerSubsystemHealthState::NotExpected
            )
            && observation.warning_counts.total() == 0;
        let state = if healthy {
            ServerOperationalHealthState::Healthy
        } else if observation.database_state == ServerSubsystemHealthState::Invalid {
            ServerOperationalHealthState::Failed
        } else {
            ServerOperationalHealthState::Degraded
        };
        let last_healthy_at_unix_ms = if healthy {
            Some(now_unix_ms)
        } else {
            inner
                .latest_health
                .as_ref()
                .and_then(|health| health.last_healthy_at_unix_ms)
                .filter(|last| *last <= now_unix_ms)
        };
        let snapshot = ServerHealthSnapshot {
            schema_version: SERVER_HEALTH_SCHEMA_VERSION,
            state,
            database_state: observation.database_state,
            listener_state: observation.listener_state,
            warning_counts: observation.warning_counts,
            migration_current_version: observation.migration_current_version,
            migration_target_version: observation.migration_target_version,
            policy_generation: observation.policy_generation,
            diagnostic_code: if healthy {
                None
            } else {
                observation.diagnostic_code
            },
            recovery_target: None,
            recovery_attempts: 0,
            next_retry_at_unix_ms: None,
            checked_at_unix_ms: now_unix_ms,
            last_healthy_at_unix_ms,
        };
        snapshot
            .validate()
            .map_err(|_| "server.health_state_unavailable")?;
        inner.latest_health = Some(snapshot.clone());
        Ok(snapshot)
    }

    pub fn cached_health(
        &self,
        scope: &ServerHealthCacheScope,
        expected_invalidation_generation: u64,
    ) -> Result<Option<ServerHealthSnapshot>, &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        if inner.invalidation_generation != expected_invalidation_generation {
            return Err("server.health_refresh_invalidated");
        }
        if inner.scope.as_ref() != Some(scope) {
            return Ok(None);
        }
        Ok(inner.latest_health.clone())
    }

    pub fn remember_success(
        &self,
        snapshot: &ServerControlSnapshot,
        expected_invalidation_generation: u64,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        if inner.invalidation_generation != expected_invalidation_generation {
            return Err("server.health_refresh_invalidated");
        }
        let Some(scope) = inner.scope.as_ref() else {
            return Err("server.health_scope_invalid");
        };
        if snapshot.workspace_id.as_deref() != Some(scope.workspace_id.as_str()) {
            return Err("server.health_scope_invalid");
        }
        if let Some(health) = snapshot.health.clone() {
            inner.latest_health = Some(health);
        }
        inner.last_successful_snapshot = Some(snapshot.clone());
        Ok(())
    }

    pub fn accept_mutation_snapshot(
        &self,
        scope: &ServerHealthCacheScope,
        expected_invalidation_generation: u64,
        snapshot: &mut ServerControlSnapshot,
        diagnostic_code: Option<&'static str>,
    ) -> Result<bool, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        if inner.invalidation_generation != expected_invalidation_generation {
            return Err("server.health_refresh_invalidated");
        }
        if inner.scope.as_ref() != Some(scope) {
            return Ok(false);
        }
        if snapshot.workspace_id.as_deref() != Some(scope.workspace_id.as_str()) {
            return Err("server.health_scope_invalid");
        }
        snapshot.health = inner.latest_health.clone();
        if let (Some(diagnostic_code), Some(health)) = (diagnostic_code, snapshot.health.as_mut()) {
            if health.state == yichen_contracts::ServerOperationalHealthState::Healthy {
                health.state = yichen_contracts::ServerOperationalHealthState::Degraded;
            }
            if health.diagnostic_code.is_none() {
                health.diagnostic_code = Some(diagnostic_code.to_owned());
            }
        }
        snapshot.stale = false;
        snapshot.stale_reason_code = None;
        inner.latest_health = snapshot.health.clone();
        inner.last_successful_snapshot = Some(snapshot.clone());
        Ok(true)
    }

    pub fn stale_snapshot(
        &self,
        scope: &ServerHealthCacheScope,
        expected_invalidation_generation: u64,
        reason_code: &'static str,
    ) -> Result<Option<ServerControlSnapshot>, &'static str> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "server.health_state_unavailable")?;
        if inner.invalidation_generation != expected_invalidation_generation {
            return Err("server.health_refresh_invalidated");
        }
        if inner.scope.as_ref() != Some(scope) {
            return Ok(None);
        }
        let Some(mut snapshot) = inner.last_successful_snapshot.clone() else {
            return Ok(None);
        };
        snapshot.health = inner.latest_health.clone();
        snapshot.stale = true;
        snapshot.pdi_server_exposed = None;
        snapshot.stale_reason_code = Some(reason_code.to_owned());
        Ok(Some(snapshot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        DESKTOP_INTERCONNECT_SCHEMA_VERSION, InterconnectListenerState,
        ServerListenerRecoveryState, ServerListenerStatus,
    };

    fn snapshot(workspace_id: &str) -> ServerControlSnapshot {
        ServerControlSnapshot {
            schema_version: DESKTOP_INTERCONNECT_SCHEMA_VERSION,
            server_supported: true,
            initialized: true,
            server_id: Some("server-a".to_owned()),
            workspace_id: Some(workspace_id.to_owned()),
            display_name: Some("Server".to_owned()),
            public_description: None,
            invitation_code: None,
            join_password_configured: false,
            registration_policy: None,
            policy_generation: 1,
            roles: Vec::new(),
            pdi_server_exposed: None,
            listener: ServerListenerStatus {
                connection_capacity: 32,
                active_connections: 0,
                rejected_connections: 0,
                worker_spawn_failures: 0,
                desired_enabled: false,
                enabled: false,
                state: InterconnectListenerState::Stopped,
                recovery_state: ServerListenerRecoveryState::NotRequested,
                listen_addresses: Vec::new(),
                tls_fingerprint: None,
                error_code: None,
            },
            pending_applications: Vec::new(),
            members: Vec::new(),
            content: Vec::new(),
            health: None,
            stale: false,
            stale_reason_code: None,
            refreshed_at_unix_ms: 1,
        }
    }

    #[test]
    fn server_pdi_exposure_is_unknown_in_stale_snapshots() {
        let state = DesktopServerHealthState::default();
        let scope = ServerHealthCacheScope::new("workspace-a", "owner-a", "device-a").unwrap();
        let generation = state.invalidation_generation().unwrap();
        state.select_scope(scope.clone(), generation).unwrap();
        let mut fresh = snapshot("workspace-a");
        fresh.pdi_server_exposed = Some(true);
        state.remember_success(&fresh, generation).unwrap();
        let stale = state.stale_snapshot(&scope, generation, "server.database_unavailable").unwrap().unwrap();
        assert!(stale.stale);
        assert_eq!(stale.pdi_server_exposed, None);
    }

    #[test]
    fn cache_is_scoped_and_clear_removes_owner_data() {
        let state = DesktopServerHealthState::default();
        let scope_a =
            ServerHealthCacheScope::new("workspace-a", "owner-a", "device-a").expect("scope");
        let scope_b =
            ServerHealthCacheScope::new("workspace-b", "owner-a", "device-a").expect("scope");
        let generation = state.invalidation_generation().expect("generation");
        state
            .select_scope(scope_a.clone(), generation)
            .expect("select scope");
        state
            .remember_success(&snapshot("workspace-a"), generation)
            .expect("remember snapshot");
        assert!(
            state
                .stale_snapshot(&scope_a, generation, "server.database_unavailable")
                .expect("cache")
                .is_some()
        );
        assert!(
            state
                .stale_snapshot(&scope_b, generation, "server.database_unavailable")
                .expect("cache")
                .is_none()
        );
        state
            .select_scope(scope_b.clone(), generation)
            .expect("change scope");
        assert!(
            state
                .stale_snapshot(&scope_b, generation, "server.database_unavailable")
                .expect("cache")
                .is_none()
        );
        state
            .remember_success(&snapshot("workspace-b"), generation)
            .expect("remember second snapshot");
        state.clear().expect("clear on logout");
        let cleared_generation = state.invalidation_generation().expect("generation");
        assert!(
            state
                .stale_snapshot(&scope_b, cleared_generation, "server.database_unavailable",)
                .expect("cache")
                .is_none()
        );
        state
            .select_scope(scope_b.clone(), cleared_generation)
            .expect("new identity scope");
        let old_refresh_observation = ServerHealthObservation::database_unavailable(
            9,
            false,
            false,
            "server.database_unavailable",
        );
        assert_eq!(
            state.record_observation(old_refresh_observation, 10, generation),
            Err("server.health_refresh_invalidated")
        );
        let stale_generation = state.invalidation_generation().expect("generation");
        state.clear().expect("second identity change");
        assert_eq!(
            state.select_scope(scope_b, stale_generation),
            Err("server.health_refresh_invalidated")
        );
    }

    #[test]
    fn read_only_observation_records_degradation_without_recovery_lease() {
        let state = DesktopServerHealthState::default();
        let scope =
            ServerHealthCacheScope::new("workspace-a", "owner-a", "device-a").expect("scope");
        let generation = state.invalidation_generation().expect("generation");
        state
            .select_scope(scope.clone(), generation)
            .expect("select scope");
        let health = state
            .record_observation(
                ServerHealthObservation::database_unavailable(
                    14,
                    true,
                    false,
                    "server.database_not_running",
                ),
                100,
                generation,
            )
            .expect("health observation");
        assert_eq!(health.state, ServerOperationalHealthState::Degraded);
        assert_eq!(health.recovery_target, None);
        assert_eq!(health.recovery_attempts, 0);
        assert_eq!(
            state.cached_health(&scope, generation).expect("cache"),
            Some(health)
        );
    }
}
