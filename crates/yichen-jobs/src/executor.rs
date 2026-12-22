use std::collections::BTreeMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobQueueLimits, JobRecord, JobState, JobStep,
    Retryability, TaskProgress,
};

use crate::queue::EffectDispatchTransition;
use crate::{JobQueueError, JobQueueErrorKind, PostgresJobQueue, has_pending_effect_dispatch};

static WORKER_POOL_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobControl {
    Continue,
    Paused,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobCleanupReason {
    Failed,
    Panicked,
}

pub enum JobStepOutcome {
    Succeeded(TaskProgress),
    Failed {
        error: ErrorEnvelope,
        retry_after_ms: Option<u64>,
    },
    Stopped,
}

pub struct JobStepDiagnostic<'a> {
    pub stage: &'a str,
    pub reason_code: &'a str,
    pub job_id: &'a str,
    pub step_id: &'a str,
    pub attempt: u32,
}

pub trait JobStepHandler: Send + Sync + 'static {
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome;

    fn preserve_cancellation_on_success(&self) -> bool {
        false
    }

    fn diagnostic_enabled(&self) -> bool {
        false
    }

    fn diagnostic(&self, _event: JobStepDiagnostic<'_>) {}

    fn cleanup(
        &self,
        _job: &JobRecord,
        _step: &JobStep,
        _reason: JobCleanupReason,
    ) -> Result<(), Box<ErrorEnvelope>> {
        Ok(())
    }
}

#[derive(Default)]
pub struct JobHandlerRegistry {
    handlers: RwLock<BTreeMap<String, Arc<dyn JobStepHandler>>>,
}

impl JobHandlerRegistry {
    pub fn register(
        &self,
        operation: impl Into<String>,
        handler: Arc<dyn JobStepHandler>,
    ) -> Result<(), JobExecutorError> {
        let operation = operation.into();
        validate_operation(&operation)?;
        let mut handlers = self
            .handlers
            .write()
            .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::RegistryUnavailable))?;
        if handlers.contains_key(&operation) {
            return Err(JobExecutorError::new(
                JobExecutorErrorKind::DuplicateHandler,
            ));
        }
        handlers.insert(operation, handler);
        Ok(())
    }

    fn resolve(
        &self,
        operation: &str,
    ) -> Result<Option<Arc<dyn JobStepHandler>>, JobExecutorError> {
        Ok(self
            .handlers
            .read()
            .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::RegistryUnavailable))?
            .get(operation)
            .cloned())
    }

    pub fn supported_operations(&self) -> Result<Vec<String>, JobExecutorError> {
        Ok(self
            .handlers
            .read()
            .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::RegistryUnavailable))?
            .keys()
            .cloned()
            .collect())
    }
}

pub struct JobExecutionContext {
    queue: Arc<PostgresJobQueue>,
    worker_id: String,
    lease_duration_ms: u64,
    job: JobRecord,
    execution_cancelled: Arc<AtomicBool>,
    queue_control_requested: Arc<AtomicBool>,
    external_cancel: Option<Arc<AtomicBool>>,
    diagnostic_handler: Option<Arc<dyn JobStepHandler>>,
}

fn dispatch_diagnostic<'a>(
    handler: &dyn JobStepHandler,
    event: impl FnOnce() -> JobStepDiagnostic<'a>,
) {
    // Observers are optional and cannot change the execution outcome, even
    // when a handler's enablement probe or diagnostic callback panics.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handler.diagnostic_enabled() {
            handler.diagnostic(event());
        }
    }));
}

#[derive(Clone)]
pub struct JobExecutionLeaseGuard {
    queue: Arc<PostgresJobQueue>,
    worker_id: String,
    job_id: String,
    step_id: String,
    attempt: u32,
    execution_cancelled: Arc<AtomicBool>,
    external_cancel: Option<Arc<AtomicBool>>,
}

struct LeaseHeartbeat {
    stop: Arc<(Mutex<bool>, Condvar)>,
    failed: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

struct QueueControlRegistration {
    queue: Arc<PostgresJobQueue>,
    job_id: String,
    signal: Weak<AtomicBool>,
}

impl Drop for QueueControlRegistration {
    fn drop(&mut self) {
        self.queue
            .unregister_control_signal(&self.job_id, &self.signal);
    }
}

impl LeaseHeartbeat {
    fn start(
        queue: Arc<PostgresJobQueue>,
        job_id: String,
        worker_id: String,
        lease_duration_ms: u64,
        execution_cancelled: Arc<AtomicBool>,
        external_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, JobExecutorError> {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let failed = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_failed = Arc::clone(&failed);
        let thread_cancelled = Arc::clone(&execution_cancelled);
        let interval = Duration::from_millis((lease_duration_ms / 3).max(250));
        let cancel_poll_interval = Duration::from_millis(50);
        let handle = thread::Builder::new()
            .name(format!("yichen-job-heartbeat-{worker_id}"))
            .spawn(move || {
                let mut next_heartbeat = Instant::now() + interval;
                loop {
                    let (lock, wake) = &*thread_stop;
                    let stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
                    let wait = next_heartbeat
                        .saturating_duration_since(Instant::now())
                        .min(cancel_poll_interval);
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, wait, |stopped| !*stopped)
                        .unwrap_or_else(|error| error.into_inner());
                    if *stopped {
                        break;
                    }
                    drop(stopped);
                    if external_cancel
                        .as_ref()
                        .is_some_and(|cancel| cancel.load(Ordering::Acquire))
                    {
                        thread_cancelled.store(true, Ordering::Release);
                        break;
                    }
                    if Instant::now() < next_heartbeat {
                        continue;
                    }
                    let now = match now_unix_ms() {
                        Ok(now) => now,
                        Err(_) => {
                            thread_cancelled.store(true, Ordering::Release);
                            thread_failed.store(true, Ordering::Release);
                            break;
                        }
                    };
                    if queue
                        .heartbeat_lease(&job_id, &worker_id, now, lease_duration_ms)
                        .is_err()
                    {
                        thread_cancelled.store(true, Ordering::Release);
                        thread_failed.store(true, Ordering::Release);
                        break;
                    }
                    next_heartbeat = Instant::now() + interval;
                }
            })
            .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::WorkerUnavailable))?;
        Ok(Self {
            stop,
            failed,
            handle: Some(handle),
        })
    }

    fn finish_inner(&mut self) -> bool {
        let (lock, wake) = &*self.stop;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        wake.notify_all();
        let joined = self
            .handle
            .take()
            .is_none_or(|handle| handle.join().is_ok());
        joined && !self.failed.load(Ordering::Acquire)
    }

    fn finish(mut self) -> bool {
        self.finish_inner()
    }
}

impl Drop for LeaseHeartbeat {
    fn drop(&mut self) {
        let _ = self.finish_inner();
    }
}

impl JobExecutionContext {
    pub fn trace_formal_boundary(&self, stage: &str, reason_code: &str) {
        let Some(handler) = self.diagnostic_handler.as_deref() else {
            return;
        };
        dispatch_diagnostic(handler, || JobStepDiagnostic {
            stage,
            reason_code,
            job_id: &self.job.job_id,
            step_id: &self.step().step_id,
            attempt: self.step().attempt,
        });
    }

    fn synchronize_external_cancel(&self) {
        if self
            .external_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            self.execution_cancelled.store(true, Ordering::Release);
        }
    }

    #[must_use]
    pub fn job(&self) -> &JobRecord {
        &self.job
    }

    #[must_use]
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    #[must_use]
    pub fn step(&self) -> &JobStep {
        self.job
            .current_step_id
            .as_ref()
            .and_then(|id| self.job.steps.iter().find(|step| &step.step_id == id))
            .expect("a leased job always has a validated current step")
    }

    /// Shared cancellation observed by both the lease heartbeat and the
    /// operation handler. A lost lease and an external runtime stop therefore
    /// interrupt the same in-flight sidecar call.
    #[must_use]
    pub fn cancellation_token(&self) -> Arc<AtomicBool> {
        self.synchronize_external_cancel();
        Arc::clone(&self.execution_cancelled)
    }

    #[must_use]
    pub fn lease_guard(&self) -> JobExecutionLeaseGuard {
        JobExecutionLeaseGuard {
            queue: Arc::clone(&self.queue),
            worker_id: self.worker_id.clone(),
            job_id: self.job.job_id.clone(),
            step_id: self.step().step_id.clone(),
            attempt: self.step().attempt,
            execution_cancelled: Arc::clone(&self.execution_cancelled),
            external_cancel: self.external_cancel.clone(),
        }
    }

    #[must_use]
    pub fn execution_cancelled(&self) -> bool {
        self.synchronize_external_cancel();
        self.execution_cancelled.load(Ordering::Acquire)
    }

    /// Consumes a pause/cancel notification written by the queue command path.
    /// The caller performs one durable safe-point only when control changed.
    pub fn take_queue_control_requested(&self) -> bool {
        self.queue_control_requested.swap(false, Ordering::AcqRel)
    }

    /// Verifies ownership immediately before an irreversible business commit.
    pub fn lease_fence(&self) -> Result<(), JobQueueError> {
        self.lease_guard().lease_fence()
    }

    /// Attaches an already durable recovery checkpoint to this owned attempt.
    /// A different request binding cannot replace an existing binding.
    pub fn bind_effect_checkpoint(&mut self, binding_sha256: &str) -> Result<(), JobQueueError> {
        self.update_effect_dispatch(EffectDispatchTransition::Bind {
            binding: binding_sha256,
            minimum_revision: None,
        })
    }

    /// Attaches an existing recovery checkpoint that already has a durable
    /// reconciliation identity. It cannot raise or lower an existing binding.
    pub fn bind_effect_checkpoint_at(
        &mut self,
        binding_sha256: &str,
        checkpoint_revision: u64,
    ) -> Result<(), JobQueueError> {
        self.update_effect_dispatch(EffectDispatchTransition::Bind {
            binding: binding_sha256,
            minimum_revision: Some(checkpoint_revision),
        })
    }

    /// Fences imminent external dispatch. Only call the external operation
    /// after this succeeds.
    pub fn begin_effect_dispatch(&mut self) -> Result<(), JobQueueError> {
        self.update_effect_dispatch(EffectDispatchTransition::Begin)
    }

    /// Releases the dispatch fence only when the caller knows no effect was
    /// sent, or (for an unbound dispatch) committed its reconciliation identity.
    /// This does not acknowledge a concurrent pause or cancellation.
    pub fn finish_effect_dispatch(&mut self) -> Result<(), JobQueueError> {
        self.update_effect_dispatch(EffectDispatchTransition::Finish)
    }

    /// Publishes the new minimum recovery revision for a bound dispatch.
    /// The caller must first durably store its reconciliation identity there.
    pub fn finish_effect_dispatch_at(&mut self, checkpoint_revision: u64) -> Result<(), JobQueueError> {
        self.update_effect_dispatch(EffectDispatchTransition::FinishAt(checkpoint_revision))
    }

    /// Revokes this execution lease without authorizing retry or claiming
    /// that the effect was cancelled. A handler must return Stopped after this.
    pub fn hold_for_reconciliation(&mut self) -> Result<(), JobQueueError> {
        self.update_effect_dispatch(EffectDispatchTransition::Hold)
    }

    fn update_effect_dispatch(
        &mut self,
        transition: EffectDispatchTransition<'_>,
    ) -> Result<(), JobQueueError> {
        let rejected = || JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected);
        if !matches!(transition, EffectDispatchTransition::Hold) && self.execution_cancelled() {
            return Err(rejected());
        }
        let (step_id, attempt) = self.owned_step_identity().ok_or_else(rejected)?;
        self.job = self.queue.update_effect_dispatch(
            &self.job.job_id,
            &self.worker_id,
            step_id,
            attempt,
            now_unix_ms().map_err(|_| storage_clock_error())?,
            transition,
        )?;
        if matches!(transition, EffectDispatchTransition::Begin) && self.execution_cancelled() {
            return Err(rejected());
        }
        Ok(())
    }

    fn owned_step_identity(&self) -> Option<(&str, u32)> {
        if !matches!(self.job.state, JobState::Running | JobState::PauseRequested | JobState::CancelRequested) {
            return None;
        }
        let step_id = self.job.current_step_id.as_deref()?;
        self.job.steps.iter().find(|step| step.step_id == step_id)
            .map(|step| (step_id, step.attempt))
    }

    pub fn safe_point(
        &mut self,
        progress: TaskProgress,
        checkpoint_ref: Option<String>,
    ) -> Result<JobControl, JobQueueError> {
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        self.job = self.queue.safe_point_for_step(
            &self.job.job_id,
            &self.worker_id,
            now_unix_ms().map_err(|_| storage_clock_error())?,
            self.lease_duration_ms,
            progress,
            checkpoint_ref,
            self.owned_step_identity(),
        )?;
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        Ok(match self.job.state {
            JobState::Running => JobControl::Continue,
            JobState::Paused => JobControl::Paused,
            JobState::Cancelled => JobControl::Cancelled,
            JobState::Interrupted if has_pending_effect_dispatch(&self.job) => {
                return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
            }
            _ => return Err(storage_clock_error()),
        })
    }
}

impl JobExecutionLeaseGuard {
    fn synchronize_external_cancel(&self) {
        if self
            .external_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            self.execution_cancelled.store(true, Ordering::Release);
        }
    }

    #[must_use]
    pub fn execution_cancelled(&self) -> bool {
        self.synchronize_external_cancel();
        self.execution_cancelled.load(Ordering::Acquire)
    }

    pub fn lease_fence(&self) -> Result<(), JobQueueError> {
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        self.queue.assert_owned_step_lease(
            &self.job_id,
            &self.worker_id,
            &self.step_id,
            self.attempt,
            now_unix_ms().map_err(|_| storage_clock_error())?,
        )?;
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        Ok(())
    }

    #[must_use]
    pub fn job_id(&self) -> &str {
        &self.job_id
    }

    #[must_use]
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    #[must_use]
    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn with_lease_fence<T>(&self, operation: impl FnOnce() -> T) -> Result<T, JobQueueError> {
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        let output = self.queue.with_owned_lease_fence(
            &self.job_id,
            &self.worker_id,
            &self.step_id,
            self.attempt,
            now_unix_ms().map_err(|_| storage_clock_error())?,
            operation,
        )?;
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        Ok(output)
    }

    /// Recovery metadata only; never use this fence for business effects.
    pub fn with_recovery_checkpoint_fence<T>(&self, operation: impl FnOnce() -> T) -> Result<T, JobQueueError> {
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        let output = self.queue.with_owned_recovery_checkpoint_fence(
            &self.job_id, &self.worker_id, &self.step_id, self.attempt,
            now_unix_ms().map_err(|_| storage_clock_error())?, operation,
        )?;
        if self.execution_cancelled() {
            return Err(JobQueueError::from_kind(JobQueueErrorKind::LeaseRejected));
        }
        Ok(output)
    }
}

pub struct JobExecutor {
    queue: Arc<PostgresJobQueue>,
    handlers: Arc<JobHandlerRegistry>,
    limits: JobQueueLimits,
    external_cancel: Option<Arc<AtomicBool>>,
}

impl JobExecutor {
    pub fn new(
        queue: Arc<PostgresJobQueue>,
        handlers: Arc<JobHandlerRegistry>,
        limits: JobQueueLimits,
    ) -> Result<Self, JobExecutorError> {
        limits
            .validate()
            .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::InvalidConfiguration))?;
        Ok(Self {
            queue,
            handlers,
            limits,
            external_cancel: None,
        })
    }

    pub fn new_with_external_cancel(
        queue: Arc<PostgresJobQueue>,
        handlers: Arc<JobHandlerRegistry>,
        limits: JobQueueLimits,
        external_cancel: Arc<AtomicBool>,
    ) -> Result<Self, JobExecutorError> {
        let mut executor = Self::new(queue, handlers, limits)?;
        executor.external_cancel = Some(external_cancel);
        Ok(executor)
    }

    pub fn run_once(&self, worker_id: &str) -> Result<bool, JobExecutorError> {
        if self
            .external_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            return Ok(false);
        }
        let now = now_unix_ms()?;
        let supported = self.handlers.supported_operations()?;
        let Some(lease) = self
            .queue
            .claim_supported(worker_id, now, &self.limits, &supported)
            .map_err(JobExecutorError::queue)?
        else {
            return Ok(false);
        };
        let step = current_step(&lease.job)?.clone();
        let handler = self.handlers.resolve(&step.operation)?;
        let execution_cancelled = Arc::new(AtomicBool::new(false));
        let queue_control_requested = Arc::new(AtomicBool::new(false));
        let control_signal = self
            .queue
            .register_control_signal(&lease.job.job_id, &queue_control_requested)
            .map_err(JobExecutorError::queue)?;
        let _control_registration = QueueControlRegistration {
            queue: Arc::clone(&self.queue),
            job_id: lease.job.job_id.clone(),
            signal: control_signal,
        };
        let mut context = JobExecutionContext {
            queue: Arc::clone(&self.queue),
            worker_id: worker_id.to_owned(),
            lease_duration_ms: self.limits.lease_duration_ms,
            job: lease.job,
            execution_cancelled: Arc::clone(&execution_cancelled),
            queue_control_requested,
            external_cancel: self.external_cancel.clone(),
            diagnostic_handler: handler.clone(),
        };
        let heartbeat = LeaseHeartbeat::start(
            Arc::clone(&self.queue),
            context.job.job_id.clone(),
            worker_id.to_owned(),
            self.limits.lease_duration_ms,
            execution_cancelled,
            self.external_cancel.clone(),
        )?;
        // Registration precedes the initial safe-point. A pause/cancel that
        // committed before registration is durable in the queue row and is
        // consumed here; a later command wakes the registered signal instead.
        let initial_control =
            context.safe_point(step.progress.clone(), step.checkpoint_ref.clone());
        let initial_control = match initial_control {
            Ok(control) => control,
            Err(error) => {
                context.trace_formal_boundary(
                    "initial_safe_point_failed",
                    if error.kind() == crate::JobQueueErrorKind::LeaseRejected {
                        "lease_rejected"
                    } else {
                        "queue_failed"
                    },
                );
                let _ = heartbeat.finish();
                return Err(JobExecutorError::queue(error));
            }
        };
        if initial_control != JobControl::Continue {
            let lease_healthy = heartbeat.finish();
            return if lease_healthy {
                Ok(true)
            } else {
                Err(JobExecutorError::new(JobExecutorErrorKind::Queue))
            };
        }
        let Some(handler) = handler else {
            let error = executor_error(
                &context.job.trace.trace_id,
                "job.handler_missing",
                ErrorCategory::DependencyUnavailable,
                Retryability::Manual,
            )?;
            let result = self
                .queue
                .fail_step(&context.job.job_id, worker_id, now_unix_ms()?, error, None)
                .map_err(JobExecutorError::queue);
            let lease_healthy = heartbeat.finish();
            result?;
            return if lease_healthy {
                Ok(true)
            } else {
                Err(JobExecutorError::new(JobExecutorErrorKind::Queue))
            };
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| handler.execute(&mut context)));
        let lease_healthy = heartbeat.finish();
        if has_pending_effect_dispatch(&context.job) {
            // No handler outcome (including panic or ordinary failure cleanup)
            // can acknowledge or reissue an effect still lacking durable proof.
            if context.job.state != JobState::Interrupted {
                context.hold_for_reconciliation().map_err(JobExecutorError::queue)?;
            }
            return Ok(true);
        }
        if context.execution_cancelled() {
            context.trace_formal_boundary(
                "cancelled_before_outcome",
                if lease_healthy {
                    "lease_healthy"
                } else {
                    "heartbeat_failed"
                },
            );
            return if lease_healthy {
                Ok(true)
            } else {
                Err(JobExecutorError::new(JobExecutorErrorKind::Queue))
            };
        }
        let has_live_lease_state = matches!(
            context.job.state,
            JobState::Running | JobState::PauseRequested | JobState::CancelRequested
        );
        let intentionally_stopped = matches!(&outcome, Ok(JobStepOutcome::Stopped))
            && !has_live_lease_state;
        if !lease_healthy && !intentionally_stopped {
            context.trace_formal_boundary("heartbeat_failed_before_outcome", "");
            return Err(JobExecutorError::new(JobExecutorErrorKind::Queue));
        }
        match outcome {
            Ok(JobStepOutcome::Succeeded(progress)) => {
                if handler.preserve_cancellation_on_success() {
                    self.queue.complete_step_preserving_cancellation(
                        &context.job.job_id, worker_id, now_unix_ms()?, progress,
                    )
                } else {
                    self.queue.complete_step(&context.job.job_id, worker_id, now_unix_ms()?, progress)
                }.map_err(JobExecutorError::queue)?;
            }
            Ok(JobStepOutcome::Failed {
                error,
                retry_after_ms,
            }) => {
                let error = cleanup_error_or_original(
                    handler.as_ref(),
                    &context.job,
                    &step,
                    JobCleanupReason::Failed,
                    error,
                );
                let now = now_unix_ms()?;
                let retry_at = retry_after_ms.and_then(|delay| now.checked_add(delay));
                self.queue
                    .fail_step(&context.job.job_id, worker_id, now, error, retry_at)
                    .map_err(JobExecutorError::queue)?;
            }
            Ok(JobStepOutcome::Stopped) => {
                if has_live_lease_state {
                    context.trace_formal_boundary(
                        "stopped_with_running_lease",
                        "handler_protocol_violation",
                    );
                    return Err(JobExecutorError::new(
                        JobExecutorErrorKind::HandlerProtocolViolation,
                    ));
                }
            }
            Err(_) => {
                let error = executor_error(
                    &context.job.trace.trace_id,
                    "job.handler_panicked",
                    ErrorCategory::Internal,
                    Retryability::Never,
                )?;
                let error = cleanup_error_or_original(
                    handler.as_ref(),
                    &context.job,
                    &step,
                    JobCleanupReason::Panicked,
                    error,
                );
                self.queue
                    .fail_step(&context.job.job_id, worker_id, now_unix_ms()?, error, None)
                    .map_err(JobExecutorError::queue)?;
            }
        }
        Ok(true)
    }
}

pub struct JobWorkerPool {
    stop: Arc<(Mutex<bool>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
}

impl JobWorkerPool {
    pub fn start(
        executor: Arc<JobExecutor>,
        worker_count: u32,
        poll_interval: Duration,
    ) -> Result<Self, JobExecutorError> {
        if worker_count == 0
            || worker_count > executor.limits.max_concurrent
            || !(Duration::from_millis(100)..=Duration::from_secs(60)).contains(&poll_interval)
        {
            return Err(JobExecutorError::new(
                JobExecutorErrorKind::InvalidConfiguration,
            ));
        }
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let mut workers = Vec::with_capacity(worker_count as usize);
        let pool_sequence = WORKER_POOL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let pool_started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::Clock))?
            .as_nanos();
        let pool_namespace = format!("{}-{pool_started_at}-{pool_sequence}", std::process::id());
        for index in 0..worker_count {
            let executor = Arc::clone(&executor);
            let stop_signal = Arc::clone(&stop);
            let worker_id = format!("job-worker-{pool_namespace}-{index}");
            workers.push(thread::spawn(move || {
                loop {
                    let (lock, wake) = &*stop_signal;
                    let stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
                    if *stopped {
                        break;
                    }
                    drop(stopped);
                    let _ = executor.run_once(&worker_id);
                    let stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
                    let (stopped, _) = wake
                        .wait_timeout_while(stopped, poll_interval, |stopped| !*stopped)
                        .unwrap_or_else(|error| error.into_inner());
                    if *stopped {
                        break;
                    }
                }
            }));
        }
        Ok(Self { stop, workers })
    }

    fn signal_shutdown(&self) {
        let (lock, wake) = &*self.stop;
        *lock.lock().unwrap_or_else(|error| error.into_inner()) = true;
        wake.notify_all();
    }

    pub fn shutdown_timeout(&mut self, timeout: Duration) -> bool {
        self.signal_shutdown();
        let deadline = Instant::now() + timeout;
        let mut retained = Vec::new();
        for worker in self.workers.drain(..) {
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if worker.is_finished() {
                let _ = worker.join();
            } else {
                retained.push(worker);
            }
        }
        self.workers = retained;
        self.workers.is_empty()
    }

    pub fn shutdown(&mut self) {
        self.signal_shutdown();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Drop for JobWorkerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobExecutorErrorKind {
    InvalidConfiguration,
    DuplicateHandler,
    RegistryUnavailable,
    Queue,
    Clock,
    WorkerUnavailable,
    HandlerProtocolViolation,
}

pub struct JobExecutorError {
    kind: JobExecutorErrorKind,
    queue_kind: Option<JobQueueErrorKind>,
}

impl JobExecutorError {
    const fn new(kind: JobExecutorErrorKind) -> Self {
        Self {
            kind,
            queue_kind: None,
        }
    }

    const fn queue(error: JobQueueError) -> Self {
        Self {
            kind: JobExecutorErrorKind::Queue,
            queue_kind: Some(error.kind()),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> JobExecutorErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn queue_kind(&self) -> Option<JobQueueErrorKind> {
        self.queue_kind
    }
}

impl fmt::Debug for JobExecutorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JobExecutorError")
            .field("kind", &self.kind)
            .field("queue_kind", &self.queue_kind)
            .finish()
    }
}

impl fmt::Display for JobExecutorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen job executor error: {:?}", self.kind)
    }
}

impl std::error::Error for JobExecutorError {}

fn current_step(job: &JobRecord) -> Result<&JobStep, JobExecutorError> {
    let current = job
        .current_step_id
        .as_ref()
        .ok_or_else(|| JobExecutorError::new(JobExecutorErrorKind::HandlerProtocolViolation))?;
    job.steps
        .iter()
        .find(|step| &step.step_id == current)
        .ok_or_else(|| JobExecutorError::new(JobExecutorErrorKind::HandlerProtocolViolation))
}

fn cleanup_error_or_original(
    handler: &dyn JobStepHandler,
    job: &JobRecord,
    step: &JobStep,
    reason: JobCleanupReason,
    original: ErrorEnvelope,
) -> ErrorEnvelope {
    match handler.cleanup(job, step, reason) {
        Ok(()) => original,
        Err(cleanup) => {
            let mut cleanup = *cleanup;
            cleanup.cause_code = Some(original.code);
            cleanup
        }
    }
}

fn executor_error(
    trace_id: &str,
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<ErrorEnvelope, JobExecutorError> {
    ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Error,
        trace_id,
    )
    .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::HandlerProtocolViolation))
}

fn now_unix_ms() -> Result<u64, JobExecutorError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::Clock))?;
    u64::try_from(elapsed.as_millis())
        .map_err(|_| JobExecutorError::new(JobExecutorErrorKind::Clock))
}

pub(crate) fn validate_operation(operation: &str) -> Result<(), JobExecutorError> {
    if operation.is_empty()
        || operation.len() > 128
        || !operation.is_ascii()
        || operation.split('.').any(|part| {
            part.is_empty()
                || !part
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        })
    {
        Err(JobExecutorError::new(
            JobExecutorErrorKind::InvalidConfiguration,
        ))
    } else {
        Ok(())
    }
}

fn storage_clock_error() -> JobQueueError {
    JobQueueError::from_kind(JobQueueErrorKind::StorageUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Noop;

    impl JobStepHandler for Noop {
        fn execute(&self, _context: &mut JobExecutionContext) -> JobStepOutcome {
            unreachable!("registry test does not execute the handler")
        }
    }

    #[test]
    fn diagnostic_default_does_not_construct_an_event() {
        let constructed = std::cell::Cell::new(false);
        dispatch_diagnostic(&Noop, || {
            constructed.set(true);
            panic!("disabled diagnostics must remain lazy")
        });
        assert!(!constructed.get());
        assert!(!Noop.diagnostic_enabled());
    }

    #[test]
    fn diagnostic_enablement_and_callback_panics_are_isolated() {
        struct PanickingObserver {
            enablement_panics: bool,
            probes: AtomicU64,
            callbacks: AtomicU64,
        }
        impl JobStepHandler for PanickingObserver {
            fn execute(&self, _: &mut JobExecutionContext) -> JobStepOutcome {
                unreachable!()
            }
            fn diagnostic_enabled(&self) -> bool {
                self.probes.fetch_add(1, Ordering::Relaxed);
                assert!(!self.enablement_panics, "enablement panic");
                true
            }
            fn diagnostic(&self, _: JobStepDiagnostic<'_>) {
                self.callbacks.fetch_add(1, Ordering::Relaxed);
                panic!("callback panic");
            }
        }
        for enablement_panics in [true, false] {
            let handler = PanickingObserver {
                enablement_panics,
                probes: AtomicU64::new(0),
                callbacks: AtomicU64::new(0),
            };
            dispatch_diagnostic(&handler, || JobStepDiagnostic {
                stage: "test",
                reason_code: "",
                job_id: "job.test",
                step_id: "step.test",
                attempt: 1,
            });
            assert_eq!(handler.probes.load(Ordering::Relaxed), 1);
            assert_eq!(handler.callbacks.load(Ordering::Relaxed), u64::from(!enablement_panics));
        }
    }

    #[test]
    fn registry_rejects_invalid_and_duplicate_operations() {
        let registry = JobHandlerRegistry::default();
        assert!(registry.register("resource.scan", Arc::new(Noop)).is_ok());
        assert_eq!(
            registry
                .register("resource.scan", Arc::new(Noop))
                .expect_err("duplicate")
                .kind(),
            JobExecutorErrorKind::DuplicateHandler
        );
        assert!(
            registry
                .register("invalid operation", Arc::new(Noop))
                .is_err()
        );
    }

    #[test]
    fn worker_pool_shutdown_timeout_retains_stuck_workers_until_they_finish() {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let worker = thread::spawn(|| thread::sleep(Duration::from_millis(200)));
        let mut pool = JobWorkerPool {
            stop,
            workers: vec![worker],
        };
        let started = Instant::now();
        assert!(!pool.shutdown_timeout(Duration::from_millis(20)));
        assert!(started.elapsed() < Duration::from_millis(150));
        assert_eq!(pool.workers.len(), 1);
        thread::sleep(Duration::from_millis(220));
        assert!(pool.shutdown_timeout(Duration::from_millis(20)));
        assert!(pool.workers.is_empty());
    }

    #[test]
    fn worker_pool_shutdown_timeout_joins_responsive_workers() {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_stop = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let (lock, wake) = &*worker_stop;
            let stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
            drop(
                wake.wait_while(stopped, |stopped| !*stopped)
                    .unwrap_or_else(|error| error.into_inner()),
            );
        });
        let mut pool = JobWorkerPool {
            stop,
            workers: vec![worker],
        };
        assert!(pool.shutdown_timeout(Duration::from_secs(1)));
        assert!(pool.workers.is_empty());
    }
}
