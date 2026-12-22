use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    JobCancellation, JobControlAction, JobControlRequest, JobListRequest, JobListResult, JobRecord,
    Retryability, TraceContext,
};
use yichen_jobs::{JobQueueError, JobQueueErrorKind};

use crate::ipc::{random_hex, unix_time_ms};
use crate::postgres::DesktopPostgresState;

pub const JOB_LIST_COMMAND: &str = "job.list";
pub const JOB_CONTROL_COMMAND: &str = "job.control";

pub fn handle_list(
    state: &DesktopPostgresState,
    request: CommandEnvelope<JobListRequest>,
    authenticated: bool,
) -> Result<CommandResponseEnvelope<JobListResult>, &'static str> {
    let trace = validate_request(&request, JOB_LIST_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "job.request_invalid")?;
    if !authenticated {
        return failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    }
    match state.jobs()?.try_list(request.payload.limit) {
        Ok(jobs) => {
            CommandResponseEnvelope::succeeded(trace, request.command_id, JobListResult { jobs })
                .map_err(|_| "desktop.response_envelope_unavailable")
        }
        Err(error) => queue_failure(trace, request.command_id, error),
    }
}

pub fn handle_control(
    app: &tauri::AppHandle,
    state: &DesktopPostgresState,
    request: CommandEnvelope<JobControlRequest>,
    person_id: Option<&str>,
) -> Result<CommandResponseEnvelope<JobRecord>, &'static str> {
    let trace = validate_request(&request, JOB_CONTROL_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "job.request_invalid")?;
    let Some(person_id) = person_id else {
        return failed(
            trace,
            request.command_id,
            "identity.authentication_required",
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        );
    };
    let now = unix_time_ms()?;
    let queue = state.jobs()?;
    if request.payload.action == JobControlAction::Cancel
        && let Err(code) = crate::xingshi_formal::require_formal_cancel_evidence(
            app, &queue, &request.payload.job_id, request.payload.expected_revision,
        )
    {
        return failed(trace, request.command_id, code, ErrorCategory::Conflict, Retryability::AfterCondition);
    }
    let result = match request.payload.action {
        JobControlAction::Pause => queue.request_pause(
            &request.payload.job_id,
            request.payload.expected_revision,
            now,
        ),
        JobControlAction::Resume => queue.resume(
            &request.payload.job_id,
            request.payload.expected_revision,
            now,
        ),
        JobControlAction::Cancel => queue.request_cancel(
            &request.payload.job_id,
            request.payload.expected_revision,
            JobCancellation {
                requested_by: person_id.to_owned(),
                requested_at_unix_ms: now,
                reason_key: Some("job.cancel.user".to_owned()),
            },
            now,
        ),
    };
    match result {
        Ok(job) => CommandResponseEnvelope::succeeded(trace, request.command_id, job)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => queue_failure(trace, request.command_id, error),
    }
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn queue_failure<T>(
    trace: TraceContext,
    command_id: String,
    error: JobQueueError,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (code, category, retryability) = match error.kind() {
        JobQueueErrorKind::InvalidRecord => (
            "job.request_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        ),
        JobQueueErrorKind::DuplicateJob
        | JobQueueErrorKind::RevisionConflict
        | JobQueueErrorKind::InvalidTransition => (
            "job.state_conflict",
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
        ),
        JobQueueErrorKind::LeaseRejected => (
            "job.lease_rejected",
            ErrorCategory::Conflict,
            Retryability::AfterCondition,
        ),
        JobQueueErrorKind::StorageUnavailable => (
            "job.storage_unavailable",
            ErrorCategory::DependencyUnavailable,
            Retryability::Manual,
        ),
        JobQueueErrorKind::StorageIntegrity => (
            "job.storage_integrity_failed",
            ErrorCategory::Integrity,
            Retryability::Never,
        ),
    };
    failed(trace, command_id, code, category, retryability)
}

fn failed<T>(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}
