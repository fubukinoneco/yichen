use std::sync::Arc;

use tauri::{AppHandle, Manager};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, JobListRequest, JobListResult,
    SystemResourceSnapshot, SystemResourceSnapshotRequest, TraceContext,
    YichenCapabilityRegistrySnapshot, YichenCapabilityRegistrySnapshotRequest,
};
use yichen_jobs::JobObservationError;
use yichen_platform_windows::WindowsSystemResourceSampler;

use crate::auth::DesktopIdentityState;
use crate::capability_registry::DesktopCapabilityRegistryState;
use crate::ipc;
use crate::postgres::DesktopPostgresState;

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn authenticated_scope(app: &AppHandle) -> Result<(String, String), &'static str> {
    app.state::<DesktopIdentityState>()
        .try_authenticated_scope()?
        .ok_or("identity.authentication_required")
}

fn ensure_scope(app: &AppHandle, expected: &(String, String)) -> Result<(), &'static str> {
    if authenticated_scope(app)? != *expected {
        return Err("identity.session_changed");
    }
    Ok(())
}

#[tauri::command]
pub async fn job_status_observe_jobs(
    app: AppHandle,
    request: CommandEnvelope<JobListRequest>,
) -> Result<CommandResponseEnvelope<JobListResult>, &'static str> {
    let trace = validate_request(&request, "system_job_status.jobs")?;
    request
        .payload
        .validate()
        .map_err(|_| "job.request_invalid")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = authenticated_scope(&app)?;
        let postgres = app.state::<DesktopPostgresState>();
        let queue = postgres.jobs_observation()?;
        let jobs = queue
            .observe_list(request.payload.limit)
            .map_err(|error| match error {
                JobObservationError::Busy => "system_job_status.jobs_busy",
                JobObservationError::TimedOut => "system_job_status.jobs_timeout",
                JobObservationError::Unavailable => "job.storage_unavailable",
                JobObservationError::Integrity => "job.storage_integrity_failed",
                JobObservationError::InvalidRequest => "job.request_invalid",
            })?;
        ensure_scope(&app, &scope)?;
        if !Arc::ptr_eq(&queue, &postgres.jobs_observation()?) {
            return Err("identity.session_changed");
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, JobListResult { jobs })
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "job.runtime_worker_unavailable")?
}

#[tauri::command]
pub async fn system_job_status_observe_capability_registry(
    app: AppHandle,
    request: CommandEnvelope<YichenCapabilityRegistrySnapshotRequest>,
) -> Result<CommandResponseEnvelope<YichenCapabilityRegistrySnapshot>, &'static str> {
    let trace = validate_request(&request, "system_job_status.capability_registry")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = authenticated_scope(&app)?;
        let snapshot = app
            .state::<DesktopCapabilityRegistryState>()
            .try_snapshot(&scope.0)?;
        ensure_scope(&app, &scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "capability.registry_worker_unavailable")?
}

#[tauri::command]
pub async fn system_job_status_observe_resources(
    app: AppHandle,
    request: CommandEnvelope<SystemResourceSnapshotRequest>,
) -> Result<CommandResponseEnvelope<SystemResourceSnapshot>, &'static str> {
    let trace = validate_request(&request, "system_job_status.resources")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = authenticated_scope(&app)?;
        let snapshot = app.state::<WindowsSystemResourceSampler>().try_sample()?;
        ensure_scope(&app, &scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "system.resources_unavailable")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_observation_rejects_business_commands() {
        let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace");
        let request = CommandEnvelope::new(
            trace,
            "command-1",
            "job.list",
            JobListRequest { limit: 200 },
        )
        .expect("request");
        assert_eq!(
            validate_request(&request, "system_job_status.jobs"),
            Err("desktop.invalid_command_name")
        );
    }
}
