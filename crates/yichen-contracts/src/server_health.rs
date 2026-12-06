use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const SERVER_HEALTH_SCHEMA_VERSION: u16 = 1;
pub const SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerOperationalHealthState {
    Healthy,
    Degraded,
    Recovering,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerSubsystemHealthState {
    Healthy,
    Unavailable,
    Invalid,
    NotExpected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ServerRecoveryTarget {
    DatabaseConnection,
    Listener,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerHealthWarningCounts {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_applications: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub members: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub member_devices: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub orphan_member_devices: u32,
}

impl ServerHealthWarningCounts {
    #[must_use]
    pub const fn total(self) -> u32 {
        self.pending_applications
            .saturating_add(self.members)
            .saturating_add(self.member_devices)
            .saturating_add(self.orphan_member_devices)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ServerHealthSnapshot {
    pub schema_version: u16,
    pub state: ServerOperationalHealthState,
    pub database_state: ServerSubsystemHealthState,
    pub listener_state: ServerSubsystemHealthState,
    pub warning_counts: ServerHealthWarningCounts,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_current_version: Option<u32>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub migration_target_version: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_target: Option<ServerRecoveryTarget>,
    pub recovery_attempts: u8,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub checked_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_healthy_at_unix_ms: Option<u64>,
}

impl ServerHealthSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != SERVER_HEALTH_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        if self.migration_target_version == 0 {
            return Err(ContractValidationError::new(
                "migration_target_version",
                "must be non-zero",
            ));
        }
        if self.policy_generation == Some(0) {
            return Err(ContractValidationError::new(
                "policy_generation",
                "must be non-zero when present",
            ));
        }
        if self.checked_at_unix_ms == 0
            || self
                .last_healthy_at_unix_ms
                .is_some_and(|value| value > self.checked_at_unix_ms)
            || self
                .next_retry_at_unix_ms
                .is_some_and(|value| value <= self.checked_at_unix_ms)
        {
            return Err(ContractValidationError::new(
                "checked_at_unix_ms",
                "contains an invalid health timestamp",
            ));
        }
        if self.recovery_attempts > SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS {
            return Err(ContractValidationError::new(
                "recovery_attempts",
                "exceeds the recovery budget",
            ));
        }
        if let Some(code) = &self.diagnostic_code
            && !valid_diagnostic_code(code)
        {
            return Err(ContractValidationError::new(
                "diagnostic_code",
                "must be a stable non-secret diagnostic identifier",
            ));
        }

        match self.state {
            ServerOperationalHealthState::Healthy => {
                if self.database_state != ServerSubsystemHealthState::Healthy
                    || !matches!(
                        self.listener_state,
                        ServerSubsystemHealthState::Healthy
                            | ServerSubsystemHealthState::NotExpected
                    )
                    || self.diagnostic_code.is_some()
                    || self.warning_counts.total() != 0
                    || self.recovery_target.is_some()
                    || self.next_retry_at_unix_ms.is_some()
                {
                    return Err(ContractValidationError::new(
                        "state",
                        "healthy state contradicts subsystem health",
                    ));
                }
            }
            ServerOperationalHealthState::Recovering => {
                if self.recovery_target.is_none() || self.next_retry_at_unix_ms.is_some() {
                    return Err(ContractValidationError::new(
                        "recovery_target",
                        "is required only for the active recovery",
                    ));
                }
            }
            ServerOperationalHealthState::Failed => {
                if self.database_state == ServerSubsystemHealthState::Healthy
                    && matches!(
                        self.listener_state,
                        ServerSubsystemHealthState::Healthy
                            | ServerSubsystemHealthState::NotExpected
                    )
                {
                    return Err(ContractValidationError::new(
                        "state",
                        "failed state requires an unhealthy subsystem",
                    ));
                }
            }
            ServerOperationalHealthState::Degraded => {}
        }
        Ok(())
    }
}

fn valid_diagnostic_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_snapshot() -> ServerHealthSnapshot {
        ServerHealthSnapshot {
            schema_version: SERVER_HEALTH_SCHEMA_VERSION,
            state: ServerOperationalHealthState::Healthy,
            database_state: ServerSubsystemHealthState::Healthy,
            listener_state: ServerSubsystemHealthState::Healthy,
            warning_counts: ServerHealthWarningCounts::default(),
            migration_current_version: Some(8),
            migration_target_version: 8,
            policy_generation: Some(4),
            diagnostic_code: None,
            recovery_target: None,
            recovery_attempts: 0,
            next_retry_at_unix_ms: None,
            checked_at_unix_ms: 1_000,
            last_healthy_at_unix_ms: Some(1_000),
        }
    }

    #[test]
    fn healthy_snapshot_requires_healthy_subsystems() {
        let mut snapshot = healthy_snapshot();
        snapshot.validate().expect("healthy snapshot");
        snapshot.database_state = ServerSubsystemHealthState::Unavailable;
        assert!(snapshot.validate().is_err());
    }

    #[test]
    fn diagnostic_codes_cannot_carry_free_form_or_secret_text() {
        let mut snapshot = healthy_snapshot();
        snapshot.state = ServerOperationalHealthState::Degraded;
        snapshot.database_state = ServerSubsystemHealthState::Unavailable;
        snapshot.diagnostic_code = Some("database password was invalid".to_owned());
        assert!(snapshot.validate().is_err());
        snapshot.diagnostic_code = Some("server.database_unavailable".to_owned());
        snapshot.validate().expect("stable diagnostic code");
    }
}
