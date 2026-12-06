//! Finite leases for the existing native TLS control protocol. A lease never
//! retries a request; only a fully validated response can return its socket.
use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{
    PinnedServerCertificate, RemoteTlsClient, RemoteTlsConnection, RemoteTransportErrorKind,
    RemoteTransportTimeouts,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ControlLane {
    Control,
    LongPoll,
    LegacyResource,
}

/// Binding IDs must be non-secret digests of authenticated scope/session data.
/// Neither raw credentials nor bearer tickets belong in a pool key or its logs.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RemoteControlKey {
    pub source_id: String,
    pub principal_id: String,
    pub device_id: String,
    pub identity_epoch: String,
    pub session_binding_digest: String,
    pub lane: ControlLane,
}

#[derive(Clone, Copy)]
pub struct ControlPoolLimits {
    pub control_connections: usize,
    pub long_poll_connections: usize,
    pub legacy_resource_connections: usize,
    pub connections_per_binding: usize,
    pub cached_configs: usize,
    pub idle_ttl: Duration,
    pub connection_lifetime: Duration,
    pub max_requests_per_connection: u32,
    pub request_timeout: Duration,
}

impl Default for ControlPoolLimits {
    fn default() -> Self {
        Self {
            control_connections: 8,
            long_poll_connections: 2,
            legacy_resource_connections: 2,
            connections_per_binding: 2,
            cached_configs: 64,
            idle_ttl: Duration::from_secs(3),
            connection_lifetime: Duration::from_secs(10),
            max_requests_per_connection: 8,
            request_timeout: Duration::from_secs(15),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlPoolError {
    InvalidLimits,
    Busy,
    Unavailable,
    Configuration,
    Connect(RemoteTransportErrorKind),
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BoundKey {
    scope: RemoteControlKey,
    fingerprint: String,
    name: String,
    candidates: Vec<String>,
    strict_locator: bool,
}

struct PooledConnection {
    key: BoundKey,
    connection: RemoteTlsConnection,
    created: Instant,
    last_used: Instant,
    requests: u32,
    cancelled: Arc<AtomicBool>,
}
struct Active {
    key: BoundKey,
    cancelled: Arc<AtomicBool>,
    retired_for_locator_change: bool,
}
#[derive(Default)]
struct State {
    idle: Vec<PooledConnection>,
    active: BTreeMap<u64, Active>,
    configs: BTreeMap<(String, String), RemoteTlsClient>,
    next_id: u64,
}
struct Inner {
    limits: ControlPoolLimits,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct RemoteControlPool {
    inner: Arc<Inner>,
}

impl Default for RemoteControlPool {
    fn default() -> Self {
        Self::new(ControlPoolLimits::default()).expect("static finite control limits")
    }
}

impl RemoteControlPool {
    pub fn new(limits: ControlPoolLimits) -> Result<Self, ControlPoolError> {
        if [
            limits.control_connections,
            limits.long_poll_connections,
            limits.legacy_resource_connections,
            limits.connections_per_binding,
            limits.cached_configs,
        ]
        .contains(&0)
            || limits.max_requests_per_connection == 0
            || limits.idle_ttl.is_zero()
            || limits.connection_lifetime.is_zero()
            || limits.request_timeout.is_zero()
            || limits.idle_ttl >= Duration::from_secs(15)
        {
            return Err(ControlPoolError::InvalidLimits);
        }
        Ok(Self {
            inner: Arc::new(Inner {
                limits,
                state: Mutex::new(State::default()),
            }),
        })
    }

    pub fn checkout(
        &self,
        scope: RemoteControlKey,
        pinned: &PinnedServerCertificate,
        candidates: &[String],
    ) -> Result<RemoteControlLease, ControlPoolError> {
        self.checkout_bounded(scope, pinned, candidates, None, false)
    }

    /// An enclosing read-only budget may shorten, never extend, the original request budget.
    pub fn checkout_until(
        &self,
        scope: RemoteControlKey,
        pinned: &PinnedServerCertificate,
        candidates: &[String],
        until: Instant,
    ) -> Result<RemoteControlLease, ControlPoolError> {
        self.checkout_bounded(scope, pinned, candidates, Some(until), false)
    }

    pub fn checkout_locator(
        &self,
        scope: RemoteControlKey,
        pinned: &PinnedServerCertificate,
        locator: &str,
    ) -> Result<RemoteControlLease, ControlPoolError> {
        self.checkout_bounded(scope, pinned, &[locator.to_owned()], None, true)
    }

    pub fn checkout_locator_until(
        &self,
        scope: RemoteControlKey,
        pinned: &PinnedServerCertificate,
        locator: &str,
        until: Instant,
    ) -> Result<RemoteControlLease, ControlPoolError> {
        self.checkout_bounded(scope, pinned, &[locator.to_owned()], Some(until), true)
    }

    fn checkout_bounded(
        &self,
        scope: RemoteControlKey,
        pinned: &PinnedServerCertificate,
        candidates: &[String],
        until: Option<Instant>,
        strict_locator: bool,
    ) -> Result<RemoteControlLease, ControlPoolError> {
        if candidates.is_empty()
            || candidates.len() > 16
            || [
                &scope.source_id,
                &scope.principal_id,
                &scope.device_id,
                &scope.identity_epoch,
                &scope.session_binding_digest,
            ]
            .iter()
            .any(|value| value.is_empty() || value.len() > 128)
        {
            return Err(ControlPoolError::Configuration);
        }
        let now = Instant::now();
        let deadline = checkout_deadline(now, self.inner.limits.request_timeout, until)?;
        let key = BoundKey {
            scope,
            fingerprint: pinned.fingerprint().as_str().into(),
            name: pinned.server_name().into(),
            candidates: candidates.to_vec(),
            strict_locator,
        };
        let (id, cached, client, cancelled) = {
            let mut state = self
                .inner
                .state
                .lock()
                .map_err(|_| ControlPoolError::Unavailable)?;
            self.reap_locked(&mut state, now);
            let lane_cap = match key.scope.lane {
                ControlLane::Control => self.inner.limits.control_connections,
                ControlLane::LongPoll => self.inner.limits.long_poll_connections,
                ControlLane::LegacyResource => self.inner.limits.legacy_resource_connections,
            };
            let lane_active = state
                .active
                .values()
                .filter(|entry| entry.key.scope.lane == key.scope.lane)
                .count();
            let binding_active = state
                .active
                .values()
                .filter(|entry| entry.key == key)
                .count();
            if lane_active >= lane_cap
                || binding_active >= self.inner.limits.connections_per_binding
            {
                return Err(ControlPoolError::Busy);
            }
            let cached = state
                .idle
                .iter()
                .position(|entry| entry.key == key)
                .map(|index| state.idle.swap_remove(index));
            // Idle sockets consume the same physical capacity as active leases.
            while state
                .idle
                .iter()
                .filter(|entry| entry.key.scope.lane == key.scope.lane)
                .count()
                + lane_active
                >= lane_cap
            {
                let Some(index) = state
                    .idle
                    .iter()
                    .position(|entry| entry.key.scope.lane == key.scope.lane)
                else {
                    break;
                };
                let mut retired = state.idle.swap_remove(index);
                let _ = retired.connection.shutdown();
            }
            let config_key = (key.name.clone(), key.fingerprint.clone());
            if !state.configs.contains_key(&config_key) {
                if state.configs.len() >= self.inner.limits.cached_configs {
                    if let Some(oldest) = state.configs.keys().next().cloned() {
                        state.configs.remove(&oldest);
                    }
                }
                let timeouts = RemoteTransportTimeouts::new(
                    Duration::from_secs(5),
                    self.inner.limits.request_timeout,
                    Duration::from_secs(5),
                )
                .map_err(|_| ControlPoolError::Configuration)?;
                let client = RemoteTlsClient::new(pinned, timeouts)
                    .map_err(|_| ControlPoolError::Configuration)?;
                state.configs.insert(config_key.clone(), client);
            }
            let client = state.configs[&config_key].clone();
            let cancelled = cached.as_ref().map_or_else(
                || Arc::new(AtomicBool::new(false)),
                |entry| Arc::clone(&entry.cancelled),
            );
            state.next_id = state
                .next_id
                .checked_add(1)
                .ok_or(ControlPoolError::Unavailable)?;
            let id = state.next_id;
            state.active.insert(
                id,
                Active {
                    key: key.clone(),
                    cancelled: Arc::clone(&cancelled),
                    retired_for_locator_change: false,
                },
            );
            (id, cached, client, cancelled)
        };
        let mut entry = match cached {
            Some(entry) => entry,
            None => match if strict_locator {
                client.connect_locator_before(&candidates[0], deadline)
            } else {
                client.connect_candidates_before(candidates, deadline)
            } {
                Ok(connection) => PooledConnection {
                    key,
                    connection,
                    created: now,
                    last_used: now,
                    requests: 0,
                    cancelled,
                },
                Err(error) => {
                    if let Ok(mut state) = self.inner.state.lock() {
                        state.active.remove(&id);
                    }
                    return Err(ControlPoolError::Connect(error.kind()));
                }
            },
        };
        entry
            .connection
            .set_cancellation_signal(Arc::clone(&entry.cancelled));
        entry.connection.set_request_deadline(Some(deadline));
        Ok(RemoteControlLease {
            inner: Arc::clone(&self.inner),
            id,
            entry: Some(entry),
            reusable: false,
        })
    }

    /// Call from the host's one existing maintenance loop, not a thread per task.
    pub fn reap_idle(&self) {
        if let Ok(mut state) = self.inner.state.lock() {
            self.reap_locked(&mut state, Instant::now());
        }
    }
    pub fn invalidate_source(&self, source_id: &str) {
        self.invalidate(|key| key.source_id == source_id);
    }

    /// Address edits retire reusable sockets, not an already admitted exchange.
    pub fn retire_source_for_locator_change(
        &self,
        source_id: &str,
    ) -> Result<(), ControlPoolError> {
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| ControlPoolError::Unavailable)?;
        for active in state
            .active
            .values_mut()
            .filter(|entry| entry.key.scope.source_id == source_id)
        {
            active.retired_for_locator_change = true;
        }
        state.idle.retain_mut(|entry| {
            if entry.key.scope.source_id == source_id {
                let _ = entry.connection.shutdown();
                false
            } else {
                true
            }
        });
        Ok(())
    }
    pub fn clear(&self) {
        self.invalidate(|_| true);
    }
    fn invalidate(&self, matches: impl Fn(&RemoteControlKey) -> bool) {
        if let Ok(mut state) = self.inner.state.lock() {
            for active in state
                .active
                .values()
                .filter(|entry| matches(&entry.key.scope))
            {
                active.cancelled.store(true, Ordering::Release);
            }
            state.idle.retain_mut(|entry| {
                if matches(&entry.key.scope) {
                    let _ = entry.connection.shutdown();
                    false
                } else {
                    true
                }
            });
        }
    }
    fn reap_locked(&self, state: &mut State, now: Instant) {
        state.idle.retain_mut(|entry| {
            if entry.cancelled.load(Ordering::Acquire)
                || now.duration_since(entry.last_used) >= self.inner.limits.idle_ttl
                || now.duration_since(entry.created) >= self.inner.limits.connection_lifetime
                || entry.requests >= self.inner.limits.max_requests_per_connection
            {
                let _ = entry.connection.shutdown();
                false
            } else {
                true
            }
        });
    }
}

fn checkout_deadline(
    now: Instant,
    original: Duration,
    until: Option<Instant>,
) -> Result<Instant, ControlPoolError> {
    let original = now
        .checked_add(original)
        .ok_or(ControlPoolError::InvalidLimits)?;
    let deadline = until.map_or(original, |until| until.min(original));
    if deadline <= now {
        return Err(ControlPoolError::Connect(
            RemoteTransportErrorKind::ConnectTimedOut,
        ));
    }
    Ok(deadline)
}

pub struct RemoteControlLease {
    inner: Arc<Inner>,
    id: u64,
    entry: Option<PooledConnection>,
    reusable: bool,
}
impl RemoteControlLease {
    /// Call only after envelope, response binding, current scope and success validation.
    pub fn finish_success(mut self) {
        self.reusable = true;
    }
}
impl Deref for RemoteControlLease {
    type Target = RemoteTlsConnection;
    fn deref(&self) -> &Self::Target {
        &self.entry.as_ref().expect("live lease").connection
    }
}
impl DerefMut for RemoteControlLease {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entry.as_mut().expect("live lease").connection
    }
}
impl Drop for RemoteControlLease {
    fn drop(&mut self) {
        let Some(mut entry) = self.entry.take() else {
            return;
        };
        entry.connection.set_request_deadline(None);
        let now = Instant::now();
        entry.last_used = now;
        entry.requests += 1;
        if let Ok(mut state) = self.inner.state.lock() {
            let current_source = state
                .active
                .remove(&self.id)
                .is_some_and(|active| !active.retired_for_locator_change);
            if self.reusable
                && current_source
                && !entry.cancelled.load(Ordering::Acquire)
                && entry.requests < self.inner.limits.max_requests_per_connection
                && now.duration_since(entry.created) < self.inner.limits.connection_lifetime
            {
                state.idle.push(entry);
                return;
            }
        }
        let _ = entry.connection.shutdown();
    }
}

#[cfg(test)]
#[path = "control_pool_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "control_pool_client_budget_tests.rs"]
mod client_budget_tests;
