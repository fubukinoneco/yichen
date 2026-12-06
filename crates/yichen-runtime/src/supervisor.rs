use std::collections::VecDeque;
use std::fmt;

const MIN_PROCESS_ID_LENGTH: usize = 3;
const MAX_STABLE_CODE_LENGTH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ManagedProcessId(String);

impl ManagedProcessId {
    pub fn new(value: impl Into<String>) -> Result<Self, SupervisorContractError> {
        let value = value.into();
        let valid = (MIN_PROCESS_ID_LENGTH..=MAX_STABLE_CODE_LENGTH).contains(&value.len())
            && value.contains('.')
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
            && value.split('.').all(|segment| !segment.is_empty());
        if !valid {
            return Err(SupervisorContractError::InvalidProcessId);
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesiredProcessState {
    Running,
    Stopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessPhase {
    Stopped,
    Starting,
    Running,
    Stopping,
    RestartBackoff,
    RestartExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessHealth {
    NotApplicable,
    Pending,
    Healthy,
    Degraded,
    Unhealthy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthObservation {
    pub health: ProcessHealth,
    pub observed_at_ms: u64,
    pub diagnostic_code: Option<String>,
}

impl HealthObservation {
    pub fn validate(&self) -> Result<(), SupervisorContractError> {
        validate_diagnostic_code(self.diagnostic_code.as_deref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    UserRequest,
    ApplicationShutdown,
    ModeChange,
    Upgrade,
    DependencyUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitCause {
    Clean,
    ExitCode,
    Terminated,
    SpawnFailed,
    HealthFailed,
    Lost,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitObservation {
    pub cause: ExitCause,
    pub exit_code: Option<i32>,
    pub observed_at_ms: u64,
    pub diagnostic_code: Option<String>,
}

impl ExitObservation {
    pub fn validate(&self) -> Result<(), SupervisorContractError> {
        if (self.cause == ExitCause::ExitCode) != self.exit_code.is_some() {
            return Err(SupervisorContractError::InvalidExitObservation);
        }
        validate_diagnostic_code(self.diagnostic_code.as_deref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestartPolicy {
    pub max_attempts: u32,
    pub window_ms: u64,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl RestartPolicy {
    pub const DISABLED: Self = Self {
        max_attempts: 0,
        window_ms: 0,
        initial_backoff_ms: 0,
        max_backoff_ms: 0,
    };

    pub fn limited(
        max_attempts: u32,
        window_ms: u64,
        initial_backoff_ms: u64,
        max_backoff_ms: u64,
    ) -> Result<Self, SupervisorContractError> {
        if max_attempts == 0
            || window_ms == 0
            || initial_backoff_ms == 0
            || max_backoff_ms < initial_backoff_ms
        {
            return Err(SupervisorContractError::InvalidRestartPolicy);
        }
        Ok(Self {
            max_attempts,
            window_ms,
            initial_backoff_ms,
            max_backoff_ms,
        })
    }

    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.max_attempts > 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartDecision {
    RestartAfter { delay_ms: u64, attempt: u32 },
    Exhausted { retry_after_ms: Option<u64> },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestartBudget {
    attempts_ms: VecDeque<u64>,
}

impl RestartBudget {
    #[must_use]
    pub fn attempts_in_window(&self) -> usize {
        self.attempts_ms.len()
    }

    pub fn record_failure(&mut self, policy: RestartPolicy, now_ms: u64) -> RestartDecision {
        if !policy.is_enabled() {
            return RestartDecision::Exhausted {
                retry_after_ms: None,
            };
        }

        let cutoff = now_ms.saturating_sub(policy.window_ms);
        while self
            .attempts_ms
            .front()
            .is_some_and(|attempt| *attempt <= cutoff)
        {
            self.attempts_ms.pop_front();
        }

        if self.attempts_ms.len() >= policy.max_attempts as usize {
            let retry_after_ms = self
                .attempts_ms
                .front()
                .map(|first| first.saturating_add(policy.window_ms));
            return RestartDecision::Exhausted { retry_after_ms };
        }

        self.attempts_ms.push_back(now_ms);
        let attempt = u32::try_from(self.attempts_ms.len()).unwrap_or(u32::MAX);
        let exponent = attempt.saturating_sub(1).min(63);
        let delay_ms = policy
            .initial_backoff_ms
            .saturating_mul(1_u64 << exponent)
            .min(policy.max_backoff_ms);
        RestartDecision::RestartAfter { delay_ms, attempt }
    }

    pub fn clear(&mut self) {
        self.attempts_ms.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedProcessSnapshot {
    pub process_id: ManagedProcessId,
    pub desired: DesiredProcessState,
    pub phase: ProcessPhase,
    pub health: ProcessHealth,
    pub operating_system_pid: Option<u32>,
    pub restart_attempts_in_window: u32,
    pub next_restart_at_ms: Option<u64>,
    pub stop_reason: Option<StopReason>,
    pub last_exit: Option<ExitObservation>,
}

impl ManagedProcessSnapshot {
    pub fn validate(&self) -> Result<(), SupervisorContractError> {
        let pid_valid = match self.phase {
            ProcessPhase::Starting => true,
            ProcessPhase::Running | ProcessPhase::Stopping => self.operating_system_pid.is_some(),
            ProcessPhase::Stopped
            | ProcessPhase::RestartBackoff
            | ProcessPhase::RestartExhausted => self.operating_system_pid.is_none(),
        };
        if !pid_valid {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        if self.operating_system_pid == Some(0) {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        let desired_matches_phase = match self.phase {
            ProcessPhase::Stopped | ProcessPhase::Stopping => {
                self.desired == DesiredProcessState::Stopped
            }
            ProcessPhase::Starting
            | ProcessPhase::Running
            | ProcessPhase::RestartBackoff
            | ProcessPhase::RestartExhausted => self.desired == DesiredProcessState::Running,
        };
        if !desired_matches_phase {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        if self.phase == ProcessPhase::Stopping && self.stop_reason.is_none() {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        if self.phase != ProcessPhase::Stopping && self.stop_reason.is_some() {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        if self.phase == ProcessPhase::RestartBackoff && self.next_restart_at_ms.is_none() {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        if self.phase != ProcessPhase::RestartBackoff && self.next_restart_at_ms.is_some() {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        let health_allowed = match self.phase {
            ProcessPhase::Starting => self.health == ProcessHealth::Pending,
            ProcessPhase::Running => self.health != ProcessHealth::NotApplicable,
            _ => self.health == ProcessHealth::NotApplicable,
        };
        if !health_allowed {
            return Err(SupervisorContractError::InvalidSnapshot);
        }
        if let Some(last_exit) = &self.last_exit {
            last_exit.validate()?;
        }
        Ok(())
    }
}

pub trait ProcessSupervisorPort {
    type Error;

    fn request_start(&mut self, process_id: &ManagedProcessId) -> Result<(), Self::Error>;
    fn request_stop(
        &mut self,
        process_id: &ManagedProcessId,
        reason: StopReason,
    ) -> Result<(), Self::Error>;
    fn snapshot(
        &self,
        process_id: &ManagedProcessId,
    ) -> Result<ManagedProcessSnapshot, Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupervisorContractError {
    InvalidProcessId,
    InvalidDiagnosticCode,
    InvalidExitObservation,
    InvalidRestartPolicy,
    InvalidSnapshot,
}

impl fmt::Display for SupervisorContractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidProcessId => "managed process ID is invalid",
            Self::InvalidDiagnosticCode => "diagnostic code is invalid",
            Self::InvalidExitObservation => "exit observation is inconsistent",
            Self::InvalidRestartPolicy => "restart policy is invalid",
            Self::InvalidSnapshot => "managed process snapshot is inconsistent",
        })
    }
}

impl std::error::Error for SupervisorContractError {}

fn validate_diagnostic_code(value: Option<&str>) -> Result<(), SupervisorContractError> {
    let Some(value) = value else {
        return Ok(());
    };
    let valid = value.len() <= MAX_STABLE_CODE_LENGTH
        && value.contains('.')
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'_'
        })
        && value.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(SupervisorContractError::InvalidDiagnosticCode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> RestartPolicy {
        RestartPolicy::limited(3, 60_000, 1_000, 8_000).expect("valid policy")
    }

    #[test]
    fn process_ids_are_stable_namespaces() {
        assert!(ManagedProcessId::new("runtime.postgres").is_ok());
        assert!(ManagedProcessId::new("Postgres").is_err());
        assert!(ManagedProcessId::new("runtime..postgres").is_err());
    }

    #[test]
    fn restart_budget_applies_backoff_and_stops_at_limit() {
        let mut budget = RestartBudget::default();
        assert_eq!(
            budget.record_failure(policy(), 10_000),
            RestartDecision::RestartAfter {
                delay_ms: 1_000,
                attempt: 1
            }
        );
        assert_eq!(
            budget.record_failure(policy(), 11_000),
            RestartDecision::RestartAfter {
                delay_ms: 2_000,
                attempt: 2
            }
        );
        assert_eq!(
            budget.record_failure(policy(), 12_000),
            RestartDecision::RestartAfter {
                delay_ms: 4_000,
                attempt: 3
            }
        );
        assert_eq!(
            budget.record_failure(policy(), 13_000),
            RestartDecision::Exhausted {
                retry_after_ms: Some(70_000)
            }
        );
    }

    #[test]
    fn restart_budget_recovers_after_sliding_window() {
        let mut budget = RestartBudget::default();
        for now in [10_000, 11_000, 12_000] {
            let _ = budget.record_failure(policy(), now);
        }

        assert_eq!(
            budget.record_failure(policy(), 71_001),
            RestartDecision::RestartAfter {
                delay_ms: 2_000,
                attempt: 2
            }
        );
    }

    #[test]
    fn disabled_restart_policy_never_schedules_work() {
        assert_eq!(
            RestartBudget::default().record_failure(RestartPolicy::DISABLED, 1),
            RestartDecision::Exhausted {
                retry_after_ms: None
            }
        );
    }

    #[test]
    fn snapshots_reject_platform_handle_and_health_inconsistencies() {
        let valid = ManagedProcessSnapshot {
            process_id: ManagedProcessId::new("runtime.postgres").expect("valid ID"),
            desired: DesiredProcessState::Running,
            phase: ProcessPhase::Running,
            health: ProcessHealth::Healthy,
            operating_system_pid: Some(42),
            restart_attempts_in_window: 0,
            next_restart_at_ms: None,
            stop_reason: None,
            last_exit: None,
        };
        assert!(valid.validate().is_ok());

        let mut invalid = valid;
        invalid.operating_system_pid = None;
        assert_eq!(
            invalid.validate(),
            Err(SupervisorContractError::InvalidSnapshot)
        );

        invalid.phase = ProcessPhase::Starting;
        invalid.health = ProcessHealth::Pending;
        assert!(invalid.validate().is_ok());
    }

    #[test]
    fn exit_code_is_only_present_for_exit_code_cause() {
        let invalid = ExitObservation {
            cause: ExitCause::Clean,
            exit_code: Some(0),
            observed_at_ms: 1,
            diagnostic_code: None,
        };
        assert_eq!(
            invalid.validate(),
            Err(SupervisorContractError::InvalidExitObservation)
        );
    }

    #[test]
    fn diagnostic_codes_use_the_project_namespace_segment_rules() {
        let observation = ExitObservation {
            cause: ExitCause::HealthFailed,
            exit_code: None,
            observed_at_ms: 1,
            diagnostic_code: Some("beichen.health_probe_failed".to_owned()),
        };
        assert!(observation.validate().is_ok());

        let invalid = ExitObservation {
            diagnostic_code: Some("Beichen.health-failed".to_owned()),
            ..observation
        };
        assert_eq!(
            invalid.validate(),
            Err(SupervisorContractError::InvalidDiagnosticCode)
        );
    }
}
