//! Native coordinator for the shared channel owner and Workbench's cache fence.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use yichen_contracts::SidecarHostRequest;
use yichen_managed_sidecar::{MANAGED_SIDECAR_CHANNEL_OWNER_ROUTE, ManagedSidecarChannelStatePort};

const ACK_TIMEOUT: Duration = Duration::from_millis(450);
const ISOLATION_TIMEOUT: Duration = Duration::from_millis(550);
const PAUSE_TIMEOUT: Duration = Duration::from_millis(1_800);
const UNAVAILABLE: &str = "channels.host_state_unavailable";
const STALE: &str = "channels.host_state_stale";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ChannelOwner {
    pub person_id: String,
    pub identity_epoch: u64,
    pub worker_generation: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChannelGrants {
    catalog_revision: u64,
    channel_grants: BTreeMap<String, String>,
    search_revision: u64,
    search_grant: Option<String>,
}

impl ChannelGrants {
    pub(crate) fn from_owner(value: Value) -> Result<Self, &'static str> {
        let grants: Self =
            serde_json::from_value(value).map_err(|_| "channels.owner_state_invalid")?;
        if grants.catalog_revision == 0
            || grants.catalog_revision > i64::MAX as u64
            || grants.search_revision > i64::MAX as u64
            || grants.channel_grants.len() > 256
            || grants
                .search_grant
                .as_ref()
                .is_some_and(|value| !valid_hex(value, 64))
            || grants
                .channel_grants
                .iter()
                .any(|(key, value)| !valid_channel_id(key) || !valid_hex(value, 64))
        {
            return Err("channels.owner_state_invalid");
        }
        Ok(grants)
    }
}

fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_channel_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|byte| byte.is_ascii_graphic())
}

#[derive(Clone, Default)]
enum Phase {
    #[default]
    Unavailable,
    Recovering,
    Ready(ChannelGrants),
}

impl Phase {
    fn payload(&self, revision: u64) -> Value {
        match self {
            Self::Ready(grants) => json!({"state_revision":revision,"status":"ready",
                "catalog_revision":grants.catalog_revision,"channel_grants":grants.channel_grants,
                "search_revision":grants.search_revision,"search_grant":grants.search_grant}),
            Self::Unavailable | Self::Recovering => json!({"state_revision":revision,
                "status":if matches!(self, Self::Recovering) { "recovering" } else { "unavailable" },
                "catalog_revision":null,"channel_grants":{},"search_revision":null,"search_grant":null}),
        }
    }
}

#[derive(Clone)]
struct Recipient {
    person_id: String,
    identity_epoch: Option<u64>,
    port: ManagedSidecarChannelStatePort,
}

#[derive(Default)]
struct State {
    revision: u64,
    identity_epoch: u64,
    person_id: Option<String>,
    owner: Option<ChannelOwner>,
    shared_granted: bool,
    initial_ready_allowed: bool,
    mutation: Option<(String, bool)>,
    phase: Phase,
    recipient: Option<Recipient>,
    sent: Option<(u64, ManagedSidecarChannelStatePort, bool)>,
    closed: bool,
}

impl State {
    fn next(&mut self, phase: Phase) -> Result<u64, &'static str> {
        self.revision = self
            .revision
            .checked_add(1)
            .filter(|value| *value <= i64::MAX as u64)
            .ok_or(UNAVAILABLE)?;
        self.phase = phase;
        self.sent = None;
        if let Some(recipient) = self.recipient.as_ref() {
            recipient.port.pause_admission(self.revision);
        }
        Ok(self.revision)
    }

    fn matches_identity(&self, owner: &ChannelOwner) -> bool {
        self.identity_epoch == owner.identity_epoch
            && self.person_id.as_deref() == Some(owner.person_id.as_str())
    }

    fn sent_for_current(&self) -> Option<bool> {
        let recipient = self.recipient.as_ref()?;
        let (revision, port, safe) = self.sent.as_ref()?;
        (*revision == self.revision && recipient.port.matches(port)).then_some(*safe)
    }

    fn sendable(&self) -> bool {
        self.revision > 0 && self.recipient.is_some() && self.sent_for_current().is_none()
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

pub(crate) struct ChannelStateCoordinator {
    shared: Arc<Shared>,
    dispatcher: Option<JoinHandle<()>>,
}

impl ChannelStateCoordinator {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let dispatcher = thread::Builder::new()
            .name("beichen-channel-state".into())
            .spawn(move || Self::dispatch(worker))
            .ok();
        Self { shared, dispatcher }
    }

    pub(crate) fn bind_workbench(
        &self,
        person_id: &str,
        port: ManagedSidecarChannelStatePort,
    ) -> Result<(), &'static str> {
        if self.dispatcher.is_none() || !port.is_current() {
            return Err(UNAVAILABLE);
        }
        let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
        if let Some(previous) = state.recipient.as_ref() {
            if previous.port.matches(&port) {
                return if previous.person_id == person_id {
                    Ok(())
                } else {
                    Err(STALE)
                };
            }
            if !previous.port.isolation_complete() {
                // The old generation must end, not just lose its current pointer.
                return Err(UNAVAILABLE);
            }
        }
        let identity_epoch =
            (state.person_id.as_deref() == Some(person_id)).then_some(state.identity_epoch);
        port.pause_admission(state.revision);
        state.recipient = Some(Recipient {
            person_id: person_id.to_owned(),
            identity_epoch,
            port,
        });
        state.sent = None;
        self.shared.changed.notify_all();
        Ok(())
    }

    pub(crate) fn identity(&self, person: Option<&str>, epoch: u64) -> Result<(), &'static str> {
        let revision = {
            let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
            if epoch <= state.identity_epoch {
                return Err(STALE);
            }
            state.identity_epoch = epoch;
            state.person_id = person.map(str::to_owned);
            if let Some(recipient) = state.recipient.as_mut()
                && recipient.identity_epoch.is_none()
                && person == Some(recipient.person_id.as_str())
            {
                recipient.identity_epoch = Some(epoch);
            }
            state.owner = None;
            state.shared_granted = false;
            state.initial_ready_allowed = false;
            state.mutation = None;
            state.next(Phase::Unavailable)?
        };
        self.await_fence(revision, PAUSE_TIMEOUT)
    }

    pub(crate) fn begin_recovery(&self, owner: ChannelOwner) -> Result<(), &'static str> {
        let revision = {
            let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
            if !state.matches_identity(&owner)
                || owner.worker_generation == 0
                || state
                    .owner
                    .as_ref()
                    .is_some_and(|current| current.worker_generation >= owner.worker_generation)
            {
                return Err(STALE);
            }
            state.owner = Some(owner);
            state.shared_granted = false;
            state.initial_ready_allowed = true;
            state.mutation = None;
            state.next(Phase::Recovering)?
        };
        self.await_fence(revision, PAUSE_TIMEOUT)
    }

    pub(crate) fn fence_current(
        &self,
        owner: &ChannelOwner,
        recovering: bool,
        timeout: Duration,
    ) -> Result<(), &'static str> {
        let revision = self.signal_fence_current(owner, recovering)?;
        self.await_fence(revision, timeout.min(PAUSE_TIMEOUT))
    }

    /// Process supervision invokes this without waiting on either pipe.
    pub(crate) fn signal_fence_current(
        &self,
        owner: &ChannelOwner,
        recovering: bool,
    ) -> Result<u64, &'static str> {
        let revision = {
            let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
            if state.owner.as_ref() != Some(owner) {
                return Err(STALE);
            }
            state.initial_ready_allowed = false;
            if !state.shared_granted
                && state.mutation.is_none()
                && (matches!(state.phase, Phase::Unavailable)
                    || recovering && matches!(state.phase, Phase::Recovering))
            {
                state.revision
            } else {
                state.shared_granted = false;
                state.mutation = None;
                state.next(if recovering {
                    Phase::Recovering
                } else {
                    Phase::Unavailable
                })?
            }
        };
        self.shared.changed.notify_all();
        Ok(revision)
    }

    pub(crate) fn fence_offline(
        &self,
        person_id: &str,
        epoch: u64,
        timeout: Duration,
    ) -> Result<(), &'static str> {
        let revision = {
            let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
            if state.identity_epoch != epoch || state.person_id.as_deref() != Some(person_id) {
                return Err(STALE);
            }
            state.initial_ready_allowed = false;
            if !state.shared_granted && state.mutation.is_none() && matches!(state.phase, Phase::Recovering)
            {
                state.revision
            } else {
                state.shared_granted = false;
                state.mutation = None;
                state.next(Phase::Recovering)?
            }
        };
        self.await_fence(revision, timeout.min(PAUSE_TIMEOUT))
    }

    pub(crate) fn shared_ready(
        &self,
        owner: &ChannelOwner,
        grants: ChannelGrants,
    ) -> Result<(), &'static str> {
        let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
        if state.owner.as_ref() != Some(owner)
            || !state.initial_ready_allowed
            || state.shared_granted
            || !matches!(state.phase, Phase::Recovering)
        {
            return Err(STALE);
        }
        state.next(Phase::Ready(grants))?;
        state.shared_granted = true;
        state.initial_ready_allowed = false;
        self.shared.changed.notify_all();
        Ok(())
    }

    pub(crate) fn owner_request(
        &self,
        owner: &ChannelOwner,
        request: &SidecarHostRequest,
    ) -> Result<Value, String> {
        if request.parent_request_id != MANAGED_SIDECAR_CHANNEL_OWNER_ROUTE {
            return Err(STALE.to_owned());
        }
        let mut payload = request
            .payload
            .as_object()
            .cloned()
            .ok_or("channels.owner_state_invalid")?;
        let mutation = payload
            .remove("mutation_id")
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|value| valid_hex(value, 32))
            .ok_or("channels.owner_state_invalid")?;
        match request.operation.as_str() {
            "host.beichen.channels.pause" if payload.is_empty() => {
                let revision = {
                    let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
                    if state.owner.as_ref() != Some(owner) || !state.shared_granted {
                        return Err(STALE.to_owned());
                    }
                    state.mutation = Some((mutation.clone(), false));
                    state.next(Phase::Recovering)?
                };
                self.await_fence(revision, PAUSE_TIMEOUT)?;
                let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
                if state.revision != revision || state.owner.as_ref() != Some(owner) {
                    return Err(STALE.to_owned());
                }
                state.mutation = Some((mutation.clone(), true));
                Ok(json!({"mutation_id":mutation,"paused":true}))
            }
            "host.beichen.channels.ready" => {
                let grants = ChannelGrants::from_owner(Value::Object(payload))?;
                let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
                if state.owner.as_ref() != Some(owner)
                    || !state.shared_granted
                    || !state
                        .mutation
                        .as_ref()
                        .is_some_and(|(id, fenced)| id == &mutation && *fenced)
                    || !matches!(state.phase, Phase::Recovering)
                {
                    return Err(STALE.to_owned());
                }
                state.mutation = None;
                state.next(Phase::Ready(grants))?;
                self.shared.changed.notify_all();
                Ok(json!({"mutation_id":mutation,"accepted":true}))
            }
            _ => Err("channels.owner_operation_denied".to_owned()),
        }
    }

    fn await_fence(&self, revision: u64, timeout: Duration) -> Result<(), &'static str> {
        let started = Instant::now();
        let mut state = self.shared.state.lock().map_err(|_| UNAVAILABLE)?;
        self.shared.changed.notify_all();
        loop {
            if state.revision != revision {
                return Err(STALE);
            }
            if state.recipient.is_none() || state.sent_for_current() == Some(true) {
                return Ok(());
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if self.dispatcher.is_none()
                || remaining.is_zero()
                || state.sent_for_current() == Some(false)
            {
                return Err(UNAVAILABLE);
            }
            (state, _) = self
                .shared
                .changed
                .wait_timeout(state, remaining)
                .map_err(|_| UNAVAILABLE)?;
        }
    }

    fn dispatch(shared: Arc<Shared>) {
        loop {
            let job = shared
                .state
                .lock()
                .ok()
                .and_then(|state| {
                    shared
                        .changed
                        .wait_while(state, |state| !state.closed && !state.sendable())
                        .ok()
                })
                .and_then(|state| {
                    if state.closed {
                        return None;
                    }
                    let recipient = state.recipient.as_ref()?.clone();
                    let phase = if recipient.identity_epoch == Some(state.identity_epoch)
                        && state.person_id.as_deref() == Some(recipient.person_id.as_str())
                    {
                        &state.phase
                    } else {
                        &Phase::Unavailable
                    };
                    Some((
                        state.revision,
                        recipient.port,
                        phase.payload(state.revision),
                    ))
                });
            let Some((revision, port, payload)) = job else {
                break;
            };
            let sent = port.publish(payload, ACK_TIMEOUT);
            let current = shared.state.lock().is_ok_and(|state| {
                state.revision == revision
                    && state
                        .recipient
                        .as_ref()
                        .is_some_and(|target| target.port.matches(&port))
            });
            if !current {
                continue;
            }
            let safe = sent.is_ok() || port.isolate(ISOLATION_TIMEOUT).is_ok();
            let Ok(mut state) = shared.state.lock() else {
                break;
            };
            if state.revision == revision
                && state
                    .recipient
                    .as_ref()
                    .is_some_and(|target| target.port.matches(&port))
            {
                state.sent = Some((revision, port, safe));
                shared.changed.notify_all();
            }
        }
    }
}

impl Drop for ChannelStateCoordinator {
    fn drop(&mut self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.closed = true;
            self.shared.changed.notify_all();
        }
        if let Some(dispatcher) = self.dispatcher.take() {
            let _ = dispatcher.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(revision: u64) -> Value {
        json!({"catalog_revision":revision,"channel_grants":{"channel-v1":"a".repeat(64)},
            "search_revision":0,"search_grant":null})
    }

    fn request(operation: &str, mutation: &str, projection: Option<Value>) -> SidecarHostRequest {
        let mut payload = projection.unwrap_or_else(|| json!({}));
        payload["mutation_id"] = json!(mutation);
        SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: MANAGED_SIDECAR_CHANNEL_OWNER_ROUTE.into(),
            gateway_request_id: "channel-test".into(),
            operation: format!("host.beichen.channels.{operation}"),
            payload,
        }
    }

    #[test]
    fn channel_state_rejects_late_owner_ready_and_wrong_mutation() {
        let coordinator = ChannelStateCoordinator::new();
        let owner = ChannelOwner {
            person_id: "test".into(),
            identity_epoch: 1,
            worker_generation: 1,
        };
        coordinator.identity(Some("test"), 1).unwrap();
        coordinator.begin_recovery(owner.clone()).unwrap();
        coordinator
            .fence_current(&owner, true, Duration::from_millis(50))
            .unwrap();
        assert_eq!(
            coordinator.shared_ready(&owner, ChannelGrants::from_owner(grants(1)).unwrap()),
            Err(STALE)
        );

        let next = ChannelOwner {
            worker_generation: 2,
            ..owner.clone()
        };
        coordinator.begin_recovery(next.clone()).unwrap();
        coordinator
            .shared_ready(&next, ChannelGrants::from_owner(grants(1)).unwrap())
            .unwrap();
        let first = "1".repeat(32);
        let second = "2".repeat(32);
        assert!(
            coordinator
                .owner_request(&owner, &request("pause", &first, None))
                .is_err()
        );
        assert_eq!(
            coordinator
                .owner_request(&next, &request("pause", &first, None))
                .unwrap()["paused"],
            true
        );
        assert!(
            coordinator
                .owner_request(&next, &request("ready", &second, Some(grants(2))))
                .is_err()
        );
        assert_eq!(
            coordinator
                .owner_request(&next, &request("ready", &first, Some(grants(2))))
                .unwrap()["accepted"],
            true
        );
        assert!(
            coordinator
                .owner_request(&next, &request("ready", &first, Some(grants(3))))
                .is_err()
        );
        coordinator.identity(None, 2).unwrap();
        assert!(
            coordinator
                .owner_request(&next, &request("pause", &second, None))
                .is_err()
        );
    }
}
