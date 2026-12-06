#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::sync::Mutex;

use yichen_contracts::{
    LlmChannelDefinition, LlmChannelReservation, LlmChannelSnapshot, LlmChannelState,
};

mod runtime;
mod tool_package;

pub use runtime::{
    LLM_JOB_STEP_OPERATION, LlmJobStepHandler, LlmPrivateRequestStore, LlmRouteCatalogPort,
    LlmRuntimePort, LlmWorkbenchOcrPort,
};
pub use tool_package::{
    FileToolPackageResolver, ToolPackageCompletionPredicate, ToolPackageManifest,
    ToolPackageResolveError, ToolPackageResolveErrorKind, ToolPackageTool,
};

const MAX_WAITING_PER_CHANNEL: usize = 10_000;
const MIN_EXPECTED_DURATION_MS: u64 = 1_000;
const MAX_EXPECTED_DURATION_MS: u64 = 86_400_000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct WaitingJob {
    job_id: String,
    expected_duration_ms: u64,
}

#[derive(Clone, Debug)]
struct ChannelRuntime {
    definition: LlmChannelDefinition,
    waiting: VecDeque<WaitingJob>,
    active: BTreeMap<String, LlmChannelReservation>,
    availability: ChannelAvailability,
    next_reservation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ChannelAvailability {
    Available,
    Blocked(String),
    Failed(String),
    Cooldown { code: String, until_unix_ms: u64 },
}

#[derive(Default)]
struct RegistryState {
    channels: BTreeMap<String, ChannelRuntime>,
    known_jobs: BTreeSet<String>,
}

#[derive(Default)]
pub struct LlmChannelRegistry {
    state: Mutex<RegistryState>,
}

impl LlmChannelRegistry {
    pub fn register(&self, definition: LlmChannelDefinition) -> Result<(), LlmChannelError> {
        definition
            .validate()
            .map_err(|_| LlmChannelError::new(LlmChannelErrorKind::InvalidDefinition))?;
        let mut state = self.state()?;
        if state.channels.contains_key(&definition.channel_id) {
            return Err(LlmChannelError::new(LlmChannelErrorKind::DuplicateChannel));
        }
        state.channels.insert(
            definition.channel_id.clone(),
            ChannelRuntime {
                definition,
                waiting: VecDeque::new(),
                active: BTreeMap::new(),
                availability: ChannelAvailability::Available,
                next_reservation: 1,
            },
        );
        Ok(())
    }

    pub fn enqueue(
        &self,
        channel_id: &str,
        job_id: impl Into<String>,
        expected_duration_ms: u64,
    ) -> Result<(), LlmChannelError> {
        if !(MIN_EXPECTED_DURATION_MS..=MAX_EXPECTED_DURATION_MS).contains(&expected_duration_ms) {
            return Err(LlmChannelError::new(LlmChannelErrorKind::InvalidJob));
        }
        let job_id = job_id.into();
        validate_id(&job_id).map_err(|_| LlmChannelError::new(LlmChannelErrorKind::InvalidJob))?;
        let mut state = self.state()?;
        if state.known_jobs.contains(&job_id) {
            return Err(LlmChannelError::new(LlmChannelErrorKind::DuplicateJob));
        }
        let channel = state
            .channels
            .get_mut(channel_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ChannelNotFound))?;
        if channel.waiting.len() >= MAX_WAITING_PER_CHANNEL {
            return Err(LlmChannelError::new(LlmChannelErrorKind::QueueFull));
        }
        channel.waiting.push_back(WaitingJob {
            job_id: job_id.clone(),
            expected_duration_ms,
        });
        state.known_jobs.insert(job_id);
        Ok(())
    }

    pub fn claim(
        &self,
        channel_id: &str,
        now_unix_ms: u64,
    ) -> Result<Option<LlmChannelReservation>, LlmChannelError> {
        if now_unix_ms == 0 {
            return Err(LlmChannelError::new(LlmChannelErrorKind::InvalidTime));
        }
        let mut state = self.state()?;
        let channel = state
            .channels
            .get_mut(channel_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ChannelNotFound))?;
        expire_cooldown(channel, now_unix_ms);
        if !channel.definition.enabled
            || channel.availability != ChannelAvailability::Available
            || channel.active.len() as u32 >= channel.definition.max_concurrent
        {
            return Ok(None);
        }
        let Some(waiting) = channel.waiting.pop_front() else {
            return Ok(None);
        };
        let reservation_id = format!("llm-reservation-{}", channel.next_reservation);
        channel.next_reservation = channel
            .next_reservation
            .checked_add(1)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::CounterExhausted))?;
        let reservation = LlmChannelReservation {
            reservation_id: reservation_id.clone(),
            channel_id: channel_id.to_owned(),
            job_id: waiting.job_id,
            started_at_unix_ms: now_unix_ms,
            expected_finish_at_unix_ms: now_unix_ms
                .checked_add(waiting.expected_duration_ms)
                .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::InvalidTime))?,
        };
        reservation
            .validate()
            .map_err(|_| LlmChannelError::new(LlmChannelErrorKind::InvalidJob))?;
        channel.active.insert(reservation_id, reservation.clone());
        Ok(Some(reservation))
    }

    pub fn release(&self, reservation: &LlmChannelReservation) -> Result<(), LlmChannelError> {
        reservation
            .validate()
            .map_err(|_| LlmChannelError::new(LlmChannelErrorKind::InvalidJob))?;
        let mut state = self.state()?;
        let channel = state
            .channels
            .get_mut(&reservation.channel_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ChannelNotFound))?;
        let active = channel
            .active
            .get(&reservation.reservation_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ReservationRejected))?;
        if active != reservation {
            return Err(LlmChannelError::new(
                LlmChannelErrorKind::ReservationRejected,
            ));
        }
        channel.active.remove(&reservation.reservation_id);
        state.known_jobs.remove(&reservation.job_id);
        Ok(())
    }

    pub fn remove_waiting(&self, channel_id: &str, job_id: &str) -> Result<bool, LlmChannelError> {
        let mut state = self.state()?;
        let channel = state
            .channels
            .get_mut(channel_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ChannelNotFound))?;
        let before = channel.waiting.len();
        channel.waiting.retain(|waiting| waiting.job_id != job_id);
        let removed = before != channel.waiting.len();
        if removed {
            state.known_jobs.remove(job_id);
        }
        Ok(removed)
    }

    pub fn set_blocked(&self, channel_id: &str, code: &str) -> Result<(), LlmChannelError> {
        self.set_availability(channel_id, ChannelAvailability::Blocked(valid_code(code)?))
    }

    pub fn set_failed(&self, channel_id: &str, code: &str) -> Result<(), LlmChannelError> {
        self.set_availability(channel_id, ChannelAvailability::Failed(valid_code(code)?))
    }

    pub fn set_cooldown(
        &self,
        channel_id: &str,
        code: &str,
        now_unix_ms: u64,
        until_unix_ms: u64,
    ) -> Result<(), LlmChannelError> {
        if now_unix_ms == 0 || until_unix_ms <= now_unix_ms {
            return Err(LlmChannelError::new(LlmChannelErrorKind::InvalidTime));
        }
        self.set_availability(
            channel_id,
            ChannelAvailability::Cooldown {
                code: valid_code(code)?,
                until_unix_ms,
            },
        )
    }

    pub fn clear_availability(&self, channel_id: &str) -> Result<(), LlmChannelError> {
        self.set_availability(channel_id, ChannelAvailability::Available)
    }

    pub fn snapshot(
        &self,
        channel_id: &str,
        now_unix_ms: u64,
    ) -> Result<LlmChannelSnapshot, LlmChannelError> {
        let mut state = self.state()?;
        let channel = state
            .channels
            .get_mut(channel_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ChannelNotFound))?;
        expire_cooldown(channel, now_unix_ms);
        snapshot(channel, now_unix_ms)
    }

    pub fn snapshots(&self, now_unix_ms: u64) -> Result<Vec<LlmChannelSnapshot>, LlmChannelError> {
        let mut state = self.state()?;
        state
            .channels
            .values_mut()
            .map(|channel| {
                expire_cooldown(channel, now_unix_ms);
                snapshot(channel, now_unix_ms)
            })
            .collect()
    }

    fn set_availability(
        &self,
        channel_id: &str,
        availability: ChannelAvailability,
    ) -> Result<(), LlmChannelError> {
        let mut state = self.state()?;
        state
            .channels
            .get_mut(channel_id)
            .ok_or_else(|| LlmChannelError::new(LlmChannelErrorKind::ChannelNotFound))?
            .availability = availability;
        Ok(())
    }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, RegistryState>, LlmChannelError> {
        self.state
            .lock()
            .map_err(|_| LlmChannelError::new(LlmChannelErrorKind::RegistryUnavailable))
    }
}

fn snapshot(
    channel: &ChannelRuntime,
    now_unix_ms: u64,
) -> Result<LlmChannelSnapshot, LlmChannelError> {
    if now_unix_ms == 0 {
        return Err(LlmChannelError::new(LlmChannelErrorKind::InvalidTime));
    }
    let (state, cooldown_until_unix_ms, status_code) = if !channel.definition.enabled {
        (
            LlmChannelState::Blocked,
            None,
            Some("llm.channel.disabled".to_owned()),
        )
    } else {
        match &channel.availability {
            ChannelAvailability::Blocked(code) => {
                (LlmChannelState::Blocked, None, Some(code.clone()))
            }
            ChannelAvailability::Failed(code) => {
                (LlmChannelState::Failed, None, Some(code.clone()))
            }
            ChannelAvailability::Cooldown {
                code,
                until_unix_ms,
            } => (
                LlmChannelState::Cooldown,
                Some(*until_unix_ms),
                Some(code.clone()),
            ),
            ChannelAvailability::Available if !channel.active.is_empty() => {
                (LlmChannelState::Running, None, None)
            }
            ChannelAvailability::Available if !channel.waiting.is_empty() => {
                (LlmChannelState::Queued, None, None)
            }
            ChannelAvailability::Available => (LlmChannelState::Idle, None, None),
        }
    };
    let active_job_ids = channel
        .active
        .values()
        .map(|reservation| reservation.job_id.clone())
        .collect::<Vec<_>>();
    let estimated_remaining_ms = estimate_remaining(channel, now_unix_ms);
    let snapshot = LlmChannelSnapshot {
        definition: channel.definition.clone(),
        state,
        active_job_ids,
        waiting_jobs: u32::try_from(channel.waiting.len())
            .map_err(|_| LlmChannelError::new(LlmChannelErrorKind::CounterExhausted))?,
        estimated_remaining_ms,
        cooldown_until_unix_ms,
        status_code,
        observed_at_unix_ms: now_unix_ms,
    };
    snapshot
        .validate()
        .map_err(|_| LlmChannelError::new(LlmChannelErrorKind::RegistryUnavailable))?;
    Ok(snapshot)
}

fn estimate_remaining(channel: &ChannelRuntime, now_unix_ms: u64) -> Option<u64> {
    let active = channel
        .active
        .values()
        .map(|reservation| {
            reservation
                .expected_finish_at_unix_ms
                .saturating_sub(now_unix_ms)
        })
        .max()
        .unwrap_or(0);
    let queued = channel.waiting.iter().fold(0_u64, |total, waiting| {
        total.saturating_add(waiting.expected_duration_ms)
    });
    let estimate = active.saturating_add(queued / u64::from(channel.definition.max_concurrent));
    (estimate > 0).then_some(estimate)
}

fn expire_cooldown(channel: &mut ChannelRuntime, now_unix_ms: u64) {
    if matches!(
        channel.availability,
        ChannelAvailability::Cooldown { until_unix_ms, .. } if until_unix_ms <= now_unix_ms
    ) {
        channel.availability = ChannelAvailability::Available;
    }
}

fn valid_code(code: &str) -> Result<String, LlmChannelError> {
    if code.is_empty()
        || code.len() > 128
        || !code.is_ascii()
        || code.split('.').any(|part| {
            part.is_empty()
                || !part
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        })
    {
        Err(LlmChannelError::new(LlmChannelErrorKind::InvalidStatus))
    } else {
        Ok(code.to_owned())
    }
}

fn validate_id(value: &str) -> Result<(), ()> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        Err(())
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LlmChannelErrorKind {
    InvalidDefinition,
    InvalidJob,
    InvalidTime,
    InvalidStatus,
    DuplicateChannel,
    ChannelNotFound,
    DuplicateJob,
    QueueFull,
    ReservationRejected,
    CounterExhausted,
    RegistryUnavailable,
}

pub struct LlmChannelError {
    kind: LlmChannelErrorKind,
}

impl LlmChannelError {
    const fn new(kind: LlmChannelErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> LlmChannelErrorKind {
        self.kind
    }
}

impl fmt::Debug for LlmChannelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LlmChannelError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for LlmChannelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen LLM channel error: {:?}", self.kind)
    }
}

impl std::error::Error for LlmChannelError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(channel_id: &str, max_concurrent: u32) -> LlmChannelDefinition {
        LlmChannelDefinition {
            channel_id: channel_id.to_owned(),
            provider_id: "provider-01".to_owned(),
            adapter: "llm.remote".to_owned(),
            model_ids: vec!["model-01".to_owned()],
            max_concurrent,
            enabled: true,
        }
    }

    #[test]
    fn channels_have_independent_fifo_and_bounded_occupancy() {
        let registry = LlmChannelRegistry::default();
        registry.register(definition("channel-a", 1)).expect("a");
        registry.register(definition("channel-b", 1)).expect("b");
        registry.enqueue("channel-a", "job-a1", 2_000).expect("a1");
        registry.enqueue("channel-a", "job-a2", 2_000).expect("a2");
        registry.enqueue("channel-b", "job-b1", 2_000).expect("b1");

        let a1 = registry
            .claim("channel-a", 1_000)
            .expect("claim")
            .expect("a1");
        assert_eq!(a1.job_id, "job-a1");
        assert!(registry.claim("channel-a", 1_001).expect("full").is_none());
        assert_eq!(
            registry
                .claim("channel-b", 1_001)
                .expect("claim b")
                .expect("b1")
                .job_id,
            "job-b1"
        );
        let snapshot = registry.snapshot("channel-a", 1_100).expect("snapshot");
        assert_eq!(snapshot.state, LlmChannelState::Running);
        assert_eq!(snapshot.waiting_jobs, 1);
        registry.release(&a1).expect("release");
        assert_eq!(
            registry
                .claim("channel-a", 1_200)
                .expect("claim")
                .expect("a2")
                .job_id,
            "job-a2"
        );
    }

    #[test]
    fn cooldown_blocks_claims_and_expires_deterministically() {
        let registry = LlmChannelRegistry::default();
        registry
            .register(definition("channel-a", 1))
            .expect("channel");
        registry.enqueue("channel-a", "job-a", 2_000).expect("job");
        registry
            .set_cooldown("channel-a", "llm.rate_limited", 1_000, 2_000)
            .expect("cooldown");
        assert!(
            registry
                .claim("channel-a", 1_500)
                .expect("blocked")
                .is_none()
        );
        assert_eq!(
            registry
                .snapshot("channel-a", 1_500)
                .expect("snapshot")
                .state,
            LlmChannelState::Cooldown
        );
        assert_eq!(
            registry
                .claim("channel-a", 2_000)
                .expect("claim")
                .expect("reservation")
                .job_id,
            "job-a"
        );
    }
}
