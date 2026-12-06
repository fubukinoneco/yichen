use std::sync::Arc;
use std::thread;
use std::time::Duration;

use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobRecord, JobStep, LlmToolboxJobRef,
    LlmToolboxPollResult, LlmToolboxPollState, LlmToolboxRoute, LlmToolboxRouteCatalogRequest,
    LlmToolboxRouteCatalogSnapshot, LlmToolboxRouteRequest, LlmToolboxSubmission,
    LlmToolboxSubmitRequest, LlmWorkbenchOcrCatalogRequest, LlmWorkbenchOcrCatalogSnapshot,
    LlmWorkbenchOcrExecutionResult, LlmWorkbenchOcrModelDescriptor,
    LlmWorkbenchOcrPolicyUpdateRequest, LlmWorkbenchOcrTaskCancelRequest,
    LlmWorkbenchOcrTaskListRequest, LlmWorkbenchOcrTaskListSnapshot, LlmWorkbenchOcrTaskReference,
    LlmWorkbenchOcrTaskSnapshot, LlmWorkbenchOcrTaskStartRequest, Retryability, TaskProgress,
    TraceContext,
};
use yichen_jobs::{
    JobCleanupReason, JobControl, JobExecutionContext, JobStepHandler, JobStepOutcome,
};

pub const LLM_JOB_STEP_OPERATION: &str = "llm.toolbox.execute";
const POLL_INTERVAL: Duration = Duration::from_millis(250);

pub trait LlmRuntimePort: Send + Sync + 'static {
    fn resolve_route(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteRequest,
    ) -> Result<LlmToolboxRoute, Box<ErrorEnvelope>>;

    fn submit(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxSubmitRequest,
    ) -> Result<LlmToolboxSubmission, Box<ErrorEnvelope>>;

    fn poll(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>>;

    fn cancel(
        &self,
        trace: &TraceContext,
        job_ref: &LlmToolboxJobRef,
    ) -> Result<LlmToolboxPollResult, Box<ErrorEnvelope>>;
}

pub trait LlmRouteCatalogPort: Send + Sync + 'static {
    fn route_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmToolboxRouteCatalogRequest,
    ) -> Result<LlmToolboxRouteCatalogSnapshot, Box<ErrorEnvelope>>;
}

/// Standard host port for Workbench-owned OCR models.
///
/// OCR is intentionally separate from chat and visual model routing. The
/// caller supplies a registered model ID and a source fence. Workbench owns
/// input staging, execution policy, persistence, recovery, and cancellation.
pub trait LlmWorkbenchOcrPort: Send + Sync + 'static {
    fn ocr_catalog(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrCatalogRequest,
    ) -> Result<LlmWorkbenchOcrCatalogSnapshot, Box<ErrorEnvelope>>;

    fn ocr_task_start(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskStartRequest,
    ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<ErrorEnvelope>>;

    fn ocr_task_status(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskReference,
    ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<ErrorEnvelope>>;

    fn ocr_task_list(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskListRequest,
    ) -> Result<LlmWorkbenchOcrTaskListSnapshot, Box<ErrorEnvelope>>;

    fn ocr_task_cancel(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskCancelRequest,
    ) -> Result<LlmWorkbenchOcrTaskSnapshot, Box<ErrorEnvelope>>;

    fn ocr_task_result(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrTaskReference,
    ) -> Result<LlmWorkbenchOcrExecutionResult, Box<ErrorEnvelope>>;

    fn ocr_policy_update(
        &self,
        trace: &TraceContext,
        request: &LlmWorkbenchOcrPolicyUpdateRequest,
    ) -> Result<LlmWorkbenchOcrModelDescriptor, Box<ErrorEnvelope>>;
}

pub trait LlmPrivateRequestStore: Send + Sync + 'static {
    fn load(
        &self,
        job_id: &str,
        step_id: &str,
    ) -> Result<LlmToolboxSubmitRequest, Box<ErrorEnvelope>>;

    fn store_result(
        &self,
        job_id: &str,
        step_id: &str,
        result: &LlmToolboxPollResult,
    ) -> Result<(), Box<ErrorEnvelope>>;
}

pub struct LlmJobStepHandler<R, S> {
    runtime: Arc<R>,
    store: Arc<S>,
}

impl<R, S> LlmJobStepHandler<R, S> {
    #[must_use]
    pub fn new(runtime: Arc<R>, store: Arc<S>) -> Self {
        Self { runtime, store }
    }
}

impl<R, S> JobStepHandler for LlmJobStepHandler<R, S>
where
    R: LlmRuntimePort,
    S: LlmPrivateRequestStore,
{
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        let job_ref = LlmToolboxJobRef {
            job_id: context.job().job_id.clone(),
            step_id: context.step().step_id.clone(),
        };
        let request = match self.store.load(&job_ref.job_id, &job_ref.step_id) {
            Ok(request) => match migrate_loaded_private_request(request, &job_ref) {
                Ok(request) => request,
                Err(()) => {
                    return failure(
                        context,
                        "llm.private_request_mismatch",
                        ErrorCategory::Integrity,
                        Retryability::Never,
                    );
                }
            },
            Err(error) => {
                return JobStepOutcome::Failed {
                    error: *error,
                    retry_after_ms: None,
                };
            }
        };
        if let Err(error) = self.runtime.submit(&context.job().trace, &request) {
            return retryable_failure(*error);
        }
        loop {
            thread::sleep(POLL_INTERVAL);
            match context.safe_point(context.step().progress.clone(), None) {
                Ok(JobControl::Continue) => {}
                Ok(JobControl::Paused | JobControl::Cancelled) => {
                    let _ = self.runtime.cancel(&context.job().trace, &job_ref);
                    return JobStepOutcome::Stopped;
                }
                Err(_) => {
                    return failure(
                        context,
                        "llm.job_control_failed",
                        ErrorCategory::DependencyUnavailable,
                        Retryability::Automatic,
                    );
                }
            }
            let result = match self.runtime.poll(&context.job().trace, &job_ref) {
                Ok(result) => result,
                Err(error) => return retryable_failure(*error),
            };
            match result.state {
                LlmToolboxPollState::Pending => {}
                LlmToolboxPollState::Succeeded => {
                    if let Err(error) =
                        self.store
                            .store_result(&job_ref.job_id, &job_ref.step_id, &result)
                    {
                        return JobStepOutcome::Failed {
                            error: *error,
                            retry_after_ms: None,
                        };
                    }
                    let total = context.step().progress.total_units.unwrap_or(1).max(1);
                    return JobStepOutcome::Succeeded(
                        TaskProgress::new(total, Some(total), Some("llm.job.completed".to_owned()))
                            .expect("static LLM completion progress is valid"),
                    );
                }
                LlmToolboxPollState::Failed => {
                    return retryable_failure(result.error.unwrap_or_else(|| {
                        error_for(
                            &context.job().trace.trace_id,
                            "llm.execution_failed",
                            ErrorCategory::Internal,
                            Retryability::Manual,
                        )
                    }));
                }
                LlmToolboxPollState::Cancelled => {
                    return failure(
                        context,
                        "llm.invocation_cancelled",
                        ErrorCategory::Conflict,
                        Retryability::Manual,
                    );
                }
            }
        }
    }

    fn cleanup(
        &self,
        job: &JobRecord,
        step: &JobStep,
        _reason: JobCleanupReason,
    ) -> Result<(), Box<ErrorEnvelope>> {
        self.runtime
            .cancel(
                &job.trace,
                &LlmToolboxJobRef {
                    job_id: job.job_id.clone(),
                    step_id: step.step_id.clone(),
                },
            )
            .map(|_| ())
    }
}

fn migrate_loaded_private_request(
    mut request: LlmToolboxSubmitRequest,
    job_ref: &LlmToolboxJobRef,
) -> Result<LlmToolboxSubmitRequest, ()> {
    if request.job_id != job_ref.job_id
        || request.step_id != job_ref.step_id
        || request.validate().is_err()
    {
        return Err(());
    }
    request.migrate_legacy_external_scheduling_controls();
    request.validate_external().map_err(|_| ())?;
    Ok(request)
}

fn retryable_failure(error: ErrorEnvelope) -> JobStepOutcome {
    let retry_after_ms = (error.retryability == Retryability::Automatic).then_some(5_000);
    JobStepOutcome::Failed {
        error,
        retry_after_ms,
    }
}

fn failure(
    context: &JobExecutionContext,
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
) -> JobStepOutcome {
    retryable_failure(error_for(
        &context.job().trace.trace_id,
        code,
        category,
        retryability,
    ))
}

fn error_for(
    trace_id: &str,
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
) -> ErrorEnvelope {
    ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Error,
        trace_id,
    )
    .expect("static LLM toolbox error contract is valid")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request() -> LlmToolboxSubmitRequest {
        LlmToolboxSubmitRequest {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
            channel_id: Some("ollama".to_owned()),
            model_id: Some("chat-model".to_owned()),
            definition_fingerprint: Some("a".repeat(64)),
            operation: yichen_contracts::LlmToolboxOperation::Chat,
            required_capabilities: Vec::new(),
            input: json!({"messages": [{"role": "user", "content": "hello"}]}),
            parameters: json!({
                "timeout_ms": 1_200_000,
                "provider_options": {
                    "provider_turn_timeout_seconds": 120,
                    "think": false
                }
            }),
        }
    }

    #[test]
    fn old_queued_request_is_upgraded_before_workbench_submission() {
        let job_ref = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        let migrated = migrate_loaded_private_request(request(), &job_ref)
            .expect("legacy durable request remains executable");

        assert!(migrated.validate_external().is_ok());
        assert!(migrated.parameters.get("timeout_ms").is_none());
        assert_eq!(
            migrated.parameters["provider_options"],
            json!({"think": false})
        );
    }

    #[test]
    fn queued_request_migration_does_not_hide_other_boundary_violations() {
        let job_ref = LlmToolboxJobRef {
            job_id: "job-1".to_owned(),
            step_id: "step-1".to_owned(),
        };
        let mut request = request();
        request.parameters["tools"] = json!([]);

        assert!(migrate_loaded_private_request(request, &job_ref).is_err());
    }
}
