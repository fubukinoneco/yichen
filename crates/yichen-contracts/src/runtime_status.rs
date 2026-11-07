use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct SystemActivitySnapshotRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SystemActivitySource {
    Beichen,
    LlmWorkbench,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct SystemActivityReadError {
    pub source: SystemActivitySource,
    pub code: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct WorkbenchTaskActivityCounts {
    pub queued: u32,
    pub active: u32,
    pub waiting: u32,
    pub cancelling: u32,
    pub finalizing: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct SystemActivitySnapshot {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_at_unix_ms: u64,
    pub beichen_running: Option<bool>,
    pub beichen_active_requests: Option<u32>,
    pub beichen_pending_requests: Option<u32>,
    pub workbench_running: Option<bool>,
    pub workbench_tasks: Option<WorkbenchTaskActivityCounts>,
    /// Counts cover one bounded page; when true they are lower bounds, not totals.
    pub workbench_tasks_has_more: bool,
    pub errors: Vec<SystemActivityReadError>,
}

impl SystemActivitySnapshot {
    #[must_use]
    pub const fn idle(observed_at_unix_ms: u64) -> Self {
        Self {
            observed_at_unix_ms,
            beichen_running: Some(false),
            beichen_active_requests: Some(0),
            beichen_pending_requests: Some(0),
            workbench_running: Some(false),
            workbench_tasks: Some(WorkbenchTaskActivityCounts {
                queued: 0,
                active: 0,
                waiting: 0,
                cancelling: 0,
                finalizing: 0,
            }),
            workbench_tasks_has_more: false,
            errors: Vec::new(),
        }
    }
}

use crate::ContractValidationError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemResourceSnapshotRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum GpuMemorySampleSource {
    NvidiaSmi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct GpuMemorySummary {
    pub adapter_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub used_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_bytes: u64,
    pub source: GpuMemorySampleSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ApplicationResourceSummary {
    pub process_count: u32,
    pub cpu_usage_milli_percent: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resident_memory_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub gpu_memory_used_bytes: Option<u64>,
}

impl ApplicationResourceSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.process_count == 0 {
            return Err(ContractValidationError::new(
                "application_resources.process_count",
                "must be greater than zero",
            ));
        }
        if self.cpu_usage_milli_percent > 100_000 {
            return Err(ContractValidationError::new(
                "application_resources.cpu_usage_milli_percent",
                "must not exceed 100 percent of the machine",
            ));
        }
        Ok(())
    }
}

impl GpuMemorySummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.adapter_count == 0 || self.total_bytes == 0 || self.used_bytes > self.total_bytes {
            return Err(ContractValidationError::new(
                "gpu_memory",
                "must describe at least one adapter with bounded memory usage",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct SystemResourceSnapshot {
    pub cpu_usage_milli_percent: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub memory_used_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub memory_total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<GpuMemorySummary>,
    pub application_resources: ApplicationResourceSummary,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sampled_at_unix_ms: u64,
}

impl SystemResourceSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.cpu_usage_milli_percent > 100_000 {
            return Err(ContractValidationError::new(
                "cpu_usage_milli_percent",
                "must not exceed 100 percent",
            ));
        }
        if self.memory_total_bytes == 0 || self.memory_used_bytes > self.memory_total_bytes {
            return Err(ContractValidationError::new(
                "memory",
                "must contain bounded physical memory usage",
            ));
        }
        if let Some(gpu_memory) = &self.gpu_memory {
            gpu_memory.validate()?;
        }
        self.application_resources.validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmWorkbenchDefaultRouteAvailability {
    Ready,
    Unavailable,
    Unconfigured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchDefaultRouteSnapshot {
    pub channel_id: Option<String>,
    pub model_id: Option<String>,
    pub availability: LlmWorkbenchDefaultRouteAvailability,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<LlmWorkbenchRoleSnapshot>,
}

impl LlmWorkbenchDefaultRouteSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let has_route = self.channel_id.is_some() && self.model_id.is_some();
        if self.channel_id.is_some() != self.model_id.is_some()
            || (self.availability == LlmWorkbenchDefaultRouteAvailability::Unconfigured)
                == has_route
        {
            return Err(ContractValidationError::new(
                "workbench_default_route",
                "must pair route identifiers with its availability",
            ));
        }
        for value in [self.channel_id.as_deref(), self.model_id.as_deref()]
            .into_iter()
            .flatten()
        {
            if value.is_empty()
                || value.len() > 128
                || value.contains('\0')
                || value.chars().any(char::is_whitespace)
            {
                return Err(ContractValidationError::new(
                    "workbench_default_route",
                    "contains an invalid route identifier",
                ));
            }
        }
        for role in &self.roles {
            if role.role.is_empty()
                || role.operation.is_empty()
                || role.role.len() > 64
                || role.operation.len() > 64
            {
                return Err(ContractValidationError::new(
                    "workbench_default_route",
                    "contains an invalid role snapshot",
                ));
            }
            let has_route = role.channel_id.is_some() && role.model_id.is_some();
            if role.channel_id.is_some() != role.model_id.is_some()
                || (role.availability == LlmWorkbenchDefaultRouteAvailability::Unconfigured)
                    == has_route
            {
                return Err(ContractValidationError::new(
                    "workbench_default_route",
                    "role snapshot must pair route identifiers with its availability",
                ));
            }
            for value in [role.channel_id.as_deref(), role.model_id.as_deref()]
                .into_iter()
                .flatten()
            {
                if value.is_empty()
                    || value.len() > 128
                    || value.contains('\0')
                    || value.chars().any(char::is_whitespace)
                {
                    return Err(ContractValidationError::new(
                        "workbench_default_route",
                        "role snapshot contains an invalid route identifier",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchRoleSnapshot {
    pub role: String,
    pub operation: String,
    pub channel_id: Option<String>,
    pub model_id: Option<String>,
    pub availability: LlmWorkbenchDefaultRouteAvailability,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmWorkbenchDefaultRouteSnapshotRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeServiceState {
    Stopped,
    Starting,
    Healthy,
    Degraded,
    Stopping,
    RestartScheduled,
    RestartExhausted,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSuggestedAction {
    None,
    Wait,
    Retry,
    RestartApplication,
    InspectStorage,
    RestoreBackup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ProcessResourceSummary {
    pub process_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resident_memory_bytes: u64,
    pub cpu_usage_milli_percent: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub disk_read_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub disk_written_bytes: u64,
}

impl ProcessResourceSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.process_count == 0 {
            return Err(ContractValidationError::new(
                "resources.process_count",
                "must be greater than zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct PostgresRuntimeStatusSummary {
    pub state: RuntimeServiceState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loopback_port: Option<u16>,
    pub restart_attempts_in_window: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub restart_in_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_code: Option<String>,
    pub suggested_action: RuntimeSuggestedAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<ProcessResourceSummary>,
}

impl PostgresRuntimeStatusSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let may_have_port = matches!(
            self.state,
            RuntimeServiceState::Starting
                | RuntimeServiceState::Healthy
                | RuntimeServiceState::Degraded
                | RuntimeServiceState::Stopping
        );
        if self.loopback_port.is_some() && !may_have_port {
            return Err(ContractValidationError::new(
                "loopback_port",
                "is not allowed for the current runtime state",
            ));
        }
        if (self.state == RuntimeServiceState::RestartScheduled) != self.restart_in_ms.is_some() {
            return Err(ContractValidationError::new(
                "restart_in_ms",
                "must only be present while restart is scheduled",
            ));
        }
        if let Some(code) = self.diagnostic_code.as_deref() {
            crate::validation::validate_namespace("diagnostic_code", code)?;
        }
        if let Some(resources) = &self.resources {
            resources.validate()?;
            if self.loopback_port.is_none() {
                return Err(ContractValidationError::new(
                    "resources",
                    "requires a running process",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_summary_requires_delay_only_while_scheduled() {
        let valid = PostgresRuntimeStatusSummary {
            state: RuntimeServiceState::RestartScheduled,
            loopback_port: None,
            restart_attempts_in_window: 1,
            restart_in_ms: Some(250),
            diagnostic_code: Some("postgres.process_exited".to_owned()),
            suggested_action: RuntimeSuggestedAction::Wait,
            resources: None,
        };
        assert!(valid.validate().is_ok());

        let mut invalid = valid;
        invalid.state = RuntimeServiceState::RestartExhausted;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn resources_require_a_running_port_and_process() {
        let summary = PostgresRuntimeStatusSummary {
            state: RuntimeServiceState::Healthy,
            loopback_port: Some(5432),
            restart_attempts_in_window: 0,
            restart_in_ms: None,
            diagnostic_code: None,
            suggested_action: RuntimeSuggestedAction::None,
            resources: Some(ProcessResourceSummary {
                process_count: 1,
                resident_memory_bytes: 1,
                cpu_usage_milli_percent: 0,
                disk_read_bytes: 0,
                disk_written_bytes: 0,
            }),
        };
        assert!(summary.validate().is_ok());
    }

    #[test]
    fn system_resource_snapshot_bounds_cpu_memory_and_optional_gpu_memory() {
        let snapshot = SystemResourceSnapshot {
            cpu_usage_milli_percent: 42_500,
            memory_used_bytes: 8,
            memory_total_bytes: 16,
            gpu_memory: Some(GpuMemorySummary {
                adapter_count: 1,
                used_bytes: 4,
                total_bytes: 12,
                source: GpuMemorySampleSource::NvidiaSmi,
            }),
            application_resources: ApplicationResourceSummary {
                process_count: 4,
                cpu_usage_milli_percent: 1_250,
                resident_memory_bytes: 2,
                gpu_memory_used_bytes: Some(1),
            },
            sampled_at_unix_ms: 1,
        };
        assert!(snapshot.validate().is_ok());

        let mut invalid = snapshot;
        invalid.cpu_usage_milli_percent = 100_001;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn workbench_default_route_preserves_configured_but_unavailable_routes() {
        let snapshot = LlmWorkbenchDefaultRouteSnapshot {
            channel_id: Some("openai".to_owned()),
            model_id: Some("gpt-4.1".to_owned()),
            availability: LlmWorkbenchDefaultRouteAvailability::Unavailable,
            roles: vec![LlmWorkbenchRoleSnapshot {
                role: "embedding".to_owned(),
                operation: "embedding".to_owned(),
                channel_id: Some("openai".to_owned()),
                model_id: Some("embed".to_owned()),
                availability: LlmWorkbenchDefaultRouteAvailability::Unavailable,
            }],
        };
        assert!(snapshot.validate().is_ok());

        let invalid = LlmWorkbenchDefaultRouteSnapshot {
            channel_id: None,
            model_id: None,
            availability: LlmWorkbenchDefaultRouteAvailability::Ready,
            roles: vec![],
        };
        assert!(invalid.validate().is_err());
    }
}
