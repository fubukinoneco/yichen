use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use yichen_contracts::REMOTE_CONTROL_MAX_FRAME_BYTES;

#[derive(Debug, Clone, Copy)]
pub struct RemoteWindowLimit {
    pub requests: u32,
    pub bytes: usize,
    pub in_flight: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct RemoteAdmissionLimits {
    pub window: Duration,
    pub max_tracked_ips: usize,
    pub max_tracked_devices: usize,
    pub max_tracked_sessions: usize,
    pub global_handshakes: u32,
    pub ip_handshakes: u32,
    pub concurrent_handshakes: usize,
    pub concurrent_ip_handshakes: usize,
    pub global: RemoteWindowLimit,
    pub device: RemoteWindowLimit,
    pub session: RemoteWindowLimit,
    pub pending_count: usize,
    pub pending_bytes: usize,
}

impl Default for RemoteAdmissionLimits {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(60),
            max_tracked_ips: 256,
            max_tracked_devices: 256,
            max_tracked_sessions: 1_024,
            global_handshakes: 120,
            ip_handshakes: 12,
            concurrent_handshakes: 32,
            concurrent_ip_handshakes: 4,
            global: RemoteWindowLimit {
                requests: 1_200,
                bytes: 32 * 1024 * 1024,
                in_flight: 64,
            },
            device: RemoteWindowLimit {
                requests: 240,
                bytes: 8 * 1024 * 1024,
                in_flight: 8,
            },
            session: RemoteWindowLimit {
                requests: 120,
                bytes: 4 * 1024 * 1024,
                in_flight: 4,
            },
            pending_count: 128,
            pending_bytes: 8 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteAdmissionError {
    RateLimited,
    CapacityExceeded,
    InvalidInput,
    Unavailable,
}

#[derive(Clone)]
pub struct RemoteAdmissionBudget {
    shared: Arc<Shared>,
}

struct Shared {
    limits: RemoteAdmissionLimits,
    state: Mutex<State>,
}
struct State {
    handshake: Usage,
    ips: HashMap<IpAddr, Usage>,
    requests: Usage,
    devices: HashMap<String, Usage>,
    sessions: HashMap<String, SessionUsage>,
    pending_count: usize,
    pending_bytes: usize,
}
struct SessionUsage {
    device: String,
    usage: Usage,
}
struct Usage {
    start: Instant,
    requests: u32,
    bytes: usize,
    in_flight: usize,
}

impl Usage {
    fn new(now: Instant) -> Self {
        Self {
            start: now,
            requests: 0,
            bytes: 0,
            in_flight: 0,
        }
    }
    fn expired(&self, now: Instant, window: Duration) -> bool {
        now.saturating_duration_since(self.start) >= window
    }
    fn refresh(&mut self, now: Instant, window: Duration) {
        if self.expired(now, window) {
            self.start = now;
            self.requests = 0;
            self.bytes = 0;
        }
    }
    fn allows(&self, bytes: usize, limit: RemoteWindowLimit) -> bool {
        self.requests < limit.requests
            && self.in_flight < limit.in_flight
            && self
                .bytes
                .checked_add(bytes)
                .is_some_and(|total| total <= limit.bytes)
    }
    fn charge(&mut self, bytes: usize) {
        self.requests += 1;
        self.bytes += bytes;
        self.in_flight += 1;
    }
}

impl Default for RemoteAdmissionBudget {
    fn default() -> Self {
        Self::new(RemoteAdmissionLimits::default()).expect("fixed bounded admission limits")
    }
}

impl RemoteAdmissionBudget {
    pub fn new(limits: RemoteAdmissionLimits) -> Result<Self, RemoteAdmissionError> {
        if limits.window.is_zero()
            || limits.window > Duration::from_secs(3_600)
            || !(1..=4_096).contains(&limits.max_tracked_ips)
            || !(1..=4_096).contains(&limits.max_tracked_devices)
            || !(1..=16_384).contains(&limits.max_tracked_sessions)
            || limits.global_handshakes == 0
            || limits.ip_handshakes == 0
            || !(1..=256).contains(&limits.concurrent_handshakes)
            || !(1..=64).contains(&limits.concurrent_ip_handshakes)
            || !(1..=1_024).contains(&limits.pending_count)
            || !(1..=32 * 1024 * 1024).contains(&limits.pending_bytes)
            || [limits.global, limits.device, limits.session]
                .iter()
                .any(|limit| {
                    limit.requests == 0
                        || limit.bytes == 0
                        || limit.bytes > 256 * 1024 * 1024
                        || limit.in_flight == 0
                        || limit.in_flight > 1_024
                })
        {
            return Err(RemoteAdmissionError::InvalidInput);
        }
        let now = Instant::now();
        Ok(Self {
            shared: Arc::new(Shared {
                limits,
                state: Mutex::new(State {
                    handshake: Usage::new(now),
                    ips: HashMap::new(),
                    requests: Usage::new(now),
                    devices: HashMap::new(),
                    sessions: HashMap::new(),
                    pending_count: 0,
                    pending_bytes: 0,
                }),
            }),
        })
    }

    /// Call before rustls/crypto. The permit lives through TLS and authentication.
    pub fn try_handshake(
        &self,
        ip: IpAddr,
        now: Instant,
    ) -> Result<RemoteHandshakePermit, RemoteAdmissionError> {
        let ip = normalize_ip(ip);
        let limits = self.shared.limits;
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| RemoteAdmissionError::Unavailable)?;
        state
            .ips
            .retain(|_, usage| usage.in_flight != 0 || !usage.expired(now, limits.window));
        state.handshake.refresh(now, limits.window);
        if !state.ips.contains_key(&ip) && state.ips.len() >= limits.max_tracked_ips {
            return Err(RemoteAdmissionError::CapacityExceeded);
        }
        let usage = state.ips.entry(ip).or_insert_with(|| Usage::new(now));
        usage.refresh(now, limits.window);
        if usage.requests >= limits.ip_handshakes
            || usage.in_flight >= limits.concurrent_ip_handshakes
            || state.handshake.requests >= limits.global_handshakes
            || state.handshake.in_flight >= limits.concurrent_handshakes
        {
            return Err(RemoteAdmissionError::RateLimited);
        }
        state
            .ips
            .get_mut(&ip)
            .expect("bounded source exists")
            .charge(0);
        state.handshake.charge(0);
        Ok(RemoteHandshakePermit {
            shared: self.shared.clone(),
            ip,
        })
    }

    /// Bind the already authenticated device and session, never caller JSON IDs.
    pub fn try_request(
        &self,
        device: &str,
        session: &str,
        bytes: usize,
        now: Instant,
    ) -> Result<RemoteRequestPermit, RemoteAdmissionError> {
        if device.is_empty()
            || device.len() > 256
            || session.is_empty()
            || session.len() > 128
            || bytes == 0
            || bytes > REMOTE_CONTROL_MAX_FRAME_BYTES + 4
        {
            return Err(RemoteAdmissionError::InvalidInput);
        }
        let limits = self.shared.limits;
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| RemoteAdmissionError::Unavailable)?;
        state
            .devices
            .retain(|_, usage| usage.in_flight != 0 || !usage.expired(now, limits.window));
        state.sessions.retain(|_, value| {
            value.usage.in_flight != 0 || !value.usage.expired(now, limits.window)
        });
        state.requests.refresh(now, limits.window);
        if (!state.devices.contains_key(device)
            && state.devices.len() >= limits.max_tracked_devices)
            || (!state.sessions.contains_key(session)
                && state.sessions.len() >= limits.max_tracked_sessions)
        {
            return Err(RemoteAdmissionError::CapacityExceeded);
        }
        let usage = state
            .devices
            .entry(device.to_owned())
            .or_insert_with(|| Usage::new(now));
        usage.refresh(now, limits.window);
        let device_allowed = usage.allows(bytes, limits.device);
        let session_usage =
            state
                .sessions
                .entry(session.to_owned())
                .or_insert_with(|| SessionUsage {
                    device: device.to_owned(),
                    usage: Usage::new(now),
                });
        session_usage.usage.refresh(now, limits.window);
        if session_usage.device != device {
            return Err(RemoteAdmissionError::InvalidInput);
        }
        if !device_allowed
            || !session_usage.usage.allows(bytes, limits.session)
            || !state.requests.allows(bytes, limits.global)
        {
            return Err(RemoteAdmissionError::RateLimited);
        }
        state.requests.charge(bytes);
        state
            .devices
            .get_mut(device)
            .expect("bounded device exists")
            .charge(bytes);
        state
            .sessions
            .get_mut(session)
            .expect("bounded session exists")
            .usage
            .charge(bytes);
        Ok(RemoteRequestPermit {
            shared: self.shared.clone(),
            device: device.to_owned(),
            session: session.to_owned(),
        })
    }

    /// Keep the permit in a pending-handshake entry and drop on consume/expiry.
    pub fn try_pending(&self, bytes: usize) -> Result<RemotePendingPermit, RemoteAdmissionError> {
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| RemoteAdmissionError::Unavailable)?;
        if bytes == 0 || bytes > REMOTE_CONTROL_MAX_FRAME_BYTES {
            return Err(RemoteAdmissionError::InvalidInput);
        }
        if state.pending_count >= self.shared.limits.pending_count
            || state
                .pending_bytes
                .checked_add(bytes)
                .is_none_or(|value| value > self.shared.limits.pending_bytes)
        {
            return Err(RemoteAdmissionError::CapacityExceeded);
        }
        state.pending_count += 1;
        state.pending_bytes += bytes;
        Ok(RemotePendingPermit {
            shared: self.shared.clone(),
            bytes,
        })
    }
}

pub struct RemoteHandshakePermit {
    shared: Arc<Shared>,
    ip: IpAddr,
}
pub struct RemoteRequestPermit {
    shared: Arc<Shared>,
    device: String,
    session: String,
}
pub struct RemotePendingPermit {
    shared: Arc<Shared>,
    bytes: usize,
}

impl Drop for RemoteHandshakePermit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.handshake.in_flight = state.handshake.in_flight.saturating_sub(1);
            if let Some(usage) = state.ips.get_mut(&self.ip) {
                usage.in_flight = usage.in_flight.saturating_sub(1);
            }
        }
    }
}
impl Drop for RemoteRequestPermit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.requests.in_flight = state.requests.in_flight.saturating_sub(1);
            if let Some(usage) = state.devices.get_mut(&self.device) {
                usage.in_flight = usage.in_flight.saturating_sub(1);
            }
            if let Some(value) = state.sessions.get_mut(&self.session) {
                value.usage.in_flight = value.usage.in_flight.saturating_sub(1);
            }
        }
    }
}
impl Drop for RemotePendingPermit {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.pending_count = state.pending_count.saturating_sub(1);
            state.pending_bytes = state.pending_bytes.saturating_sub(self.bytes);
        }
    }
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(address) => address.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        _ => ip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_limits_bound_global_per_ip_keys_and_mapped_addresses() {
        let limits = RemoteAdmissionLimits {
            max_tracked_ips: 2,
            concurrent_handshakes: 2,
            concurrent_ip_handshakes: 1,
            ip_handshakes: 2,
            global_handshakes: 3,
            ..Default::default()
        };
        let budget = RemoteAdmissionBudget::new(limits).unwrap();
        let now = Instant::now();
        let first = budget
            .try_handshake("192.168.1.2".parse().unwrap(), now)
            .unwrap();
        assert!(matches!(
            budget.try_handshake("::ffff:192.168.1.2".parse().unwrap(), now),
            Err(RemoteAdmissionError::RateLimited)
        ));
        let second = budget
            .try_handshake("192.168.1.3".parse().unwrap(), now)
            .unwrap();
        assert!(matches!(
            budget.try_handshake("192.168.1.4".parse().unwrap(), now),
            Err(RemoteAdmissionError::CapacityExceeded)
        ));
        drop((first, second));
        drop(
            budget
                .try_handshake("192.168.1.2".parse().unwrap(), now)
                .unwrap(),
        );
        assert!(matches!(
            budget.try_handshake("192.168.1.3".parse().unwrap(), now),
            Err(RemoteAdmissionError::RateLimited)
        ));
        drop(
            budget
                .try_handshake("192.168.1.4".parse().unwrap(), now + limits.window)
                .unwrap(),
        );
    }

    #[test]
    fn requests_share_device_budget_and_pending_bytes_are_released() {
        let limits = RemoteAdmissionLimits {
            device: RemoteWindowLimit {
                requests: 2,
                bytes: 12,
                in_flight: 1,
            },
            pending_count: 2,
            pending_bytes: 12,
            ..Default::default()
        };
        let budget = RemoteAdmissionBudget::new(limits).unwrap();
        let now = Instant::now();
        let request = budget.try_request("device", "session1", 6, now).unwrap();
        assert!(matches!(
            budget.try_request("device", "session2", 1, now),
            Err(RemoteAdmissionError::RateLimited)
        ));
        drop(request);
        drop(budget.try_request("device", "session2", 6, now).unwrap());
        assert!(matches!(
            budget.try_request("device", "session3", 1, now),
            Err(RemoteAdmissionError::RateLimited)
        ));
        assert!(matches!(
            budget.try_request("other", "session1", 1, now),
            Err(RemoteAdmissionError::InvalidInput)
        ));
        let pending = budget.try_pending(8).unwrap();
        assert!(matches!(
            budget.try_pending(5),
            Err(RemoteAdmissionError::CapacityExceeded)
        ));
        drop(pending);
        drop(budget.try_pending(12).unwrap());
    }
}
