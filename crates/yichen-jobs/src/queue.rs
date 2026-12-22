use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError, Weak};

use postgres::{Client, Transaction};
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobCancellation, JobLease, JobQueueLimits,
    JobRecord, JobRecoverySummary, JobState, JobStep, JobStepReplayPolicy, JobStepState, Retryability,
    TaskProgress,
};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use crate::{JobRecoveryDisposition, classify_recovery};

const EFFECT_DISPATCH_MARKER: &str = "yichen.jobs.effect_dispatch.v1";
const EFFECT_CHECKPOINT_MARKER: &str = "yichen.jobs.effect_checkpoint.v1";

#[derive(Clone, Copy)]
pub(crate) enum EffectDispatchTransition<'a> {
    Bind {
        binding: &'a str,
        minimum_revision: Option<u64>,
    },
    Begin,
    Finish,
    FinishAt(u64),
    Hold,
}

#[derive(Clone, Copy)]
struct EffectCheckpoint<'a> {
    binding: &'a str,
    minimum_revision: Option<u64>,
}

impl EffectCheckpoint<'_> {
    fn reference(self, marker: &str) -> String {
        match self.minimum_revision {
            Some(revision) => format!("{marker}.{}.{revision}", self.binding),
            None => format!("{marker}.{}", self.binding),
        }
    }
}

#[derive(Clone, Copy)]
enum EffectOrigin<'a> {
    Idempotent,
    Checkpoint(EffectCheckpoint<'a>),
}

impl EffectOrigin<'_> {
    fn pending(self) -> (JobStepReplayPolicy, Option<String>) {
        let reference = match self {
            Self::Idempotent => EFFECT_DISPATCH_MARKER.to_owned(),
            Self::Checkpoint(checkpoint) => checkpoint.reference(EFFECT_DISPATCH_MARKER),
        };
        (JobStepReplayPolicy::NonReplayable, Some(reference))
    }

    fn restored(self) -> (JobStepReplayPolicy, Option<String>) {
        match self {
            Self::Idempotent => (JobStepReplayPolicy::Idempotent, None),
            Self::Checkpoint(checkpoint) => (
                JobStepReplayPolicy::Checkpointed,
                Some(checkpoint.reference(EFFECT_CHECKPOINT_MARKER)),
            ),
        }
    }
}

const JOB_MIGRATION_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS yichen_jobs;
CREATE TABLE IF NOT EXISTS yichen_jobs.queue (
    job_id text PRIMARY KEY,
    workspace_id text NOT NULL,
    state text NOT NULL CHECK (state IN ('queued', 'running', 'paused', 'cancelled', 'succeeded', 'failed')),
    record_json jsonb NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    available_at_unix_ms bigint NOT NULL CHECK (available_at_unix_ms > 0),
    lease_owner text NULL,
    lease_expires_at_unix_ms bigint NULL,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CHECK ((lease_owner IS NULL) = (lease_expires_at_unix_ms IS NULL))
);
CREATE INDEX IF NOT EXISTS job_queue_claim_idx
ON yichen_jobs.queue (state, available_at_unix_ms, created_at_unix_ms, job_id);
CREATE INDEX IF NOT EXISTS job_queue_lease_idx
ON yichen_jobs.queue (lease_expires_at_unix_ms) WHERE lease_owner IS NOT NULL;
"#;

const CLAIM_SUPPORTED_SQL: &str = r#"
SELECT job_id, record_json, revision FROM yichen_jobs.queue
WHERE state = 'queued' AND available_at_unix_ms <= $1
  AND (
    SELECT step->>'operation'
    FROM jsonb_array_elements(record_json->'steps') WITH ORDINALITY AS pending(step, position)
    WHERE step->>'state' = 'pending'
    ORDER BY position LIMIT 1
  ) = ANY($2::text[])
ORDER BY available_at_unix_ms, created_at_unix_ms, job_id
FOR UPDATE SKIP LOCKED LIMIT 1
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobQueueErrorKind {
    InvalidRecord,
    DuplicateJob,
    LeaseRejected,
    RevisionConflict,
    StorageUnavailable,
    StorageIntegrity,
    InvalidTransition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobObservationError {
    Busy,
    TimedOut,
    Unavailable,
    Integrity,
    InvalidRequest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoppedJobCancellationDisposition {
    Cancelled,
    PreservedTerminal,
}

pub struct JobQueueError {
    kind: JobQueueErrorKind,
}

impl JobQueueError {
    const fn new(kind: JobQueueErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> JobQueueErrorKind {
        self.kind
    }

    pub(crate) const fn from_kind(kind: JobQueueErrorKind) -> Self {
        Self::new(kind)
    }
}

impl fmt::Debug for JobQueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("JobQueueError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for JobQueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen job queue error: {:?}", self.kind)
    }
}

impl std::error::Error for JobQueueError {}

pub fn job_migration_set() -> Result<MigrationSet, JobQueueError> {
    MigrationSet::new(
        MigrationModuleId::new("yichen.jobs")
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?,
        vec![
            MigrationDefinition::new(1, JOB_MIGRATION_SQL)
                .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?,
        ],
    )
    .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

pub struct PostgresJobQueue {
    client: Mutex<Client>,
    heartbeat_client: Option<Mutex<Client>>,
    observation_client: Option<Mutex<Client>>,
    control_signals: JobControlSignals,
}

#[derive(Default)]
struct JobControlSignals {
    active: Mutex<HashMap<String, Weak<AtomicBool>>>,
}

impl JobControlSignals {
    fn register(
        &self,
        job_id: &str,
        signal: &Arc<AtomicBool>,
    ) -> Result<Weak<AtomicBool>, JobQueueError> {
        let signal = Arc::downgrade(signal);
        self.active
            .lock()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .insert(job_id.to_owned(), signal.clone());
        Ok(signal)
    }

    fn unregister(&self, job_id: &str, signal: &Weak<AtomicBool>) {
        let Ok(mut signals) = self.active.lock() else {
            return;
        };
        if signals
            .get(job_id)
            .is_some_and(|registered| registered.ptr_eq(signal))
        {
            signals.remove(job_id);
        }
    }

    fn signal(&self, job_id: &str) -> bool {
        let Ok(mut signals) = self.active.lock() else {
            return false;
        };
        let Some(signal) = signals.get(job_id).and_then(Weak::upgrade) else {
            signals.remove(job_id);
            return false;
        };
        signal.store(true, Ordering::Release);
        true
    }
}

impl PostgresJobQueue {
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            heartbeat_client: None,
            observation_client: None,
            control_signals: JobControlSignals::default(),
        }
    }

    /// Builds a queue whose lease heartbeats cannot be blocked behind ordinary
    /// queue reads or a long-running queue transaction.
    #[must_use]
    pub fn new_with_heartbeat(client: Client, heartbeat_client: Client) -> Self {
        Self {
            client: Mutex::new(client),
            heartbeat_client: Some(Mutex::new(heartbeat_client)),
            observation_client: None,
            control_signals: JobControlSignals::default(),
        }
    }

    #[must_use]
    pub fn new_with_observation(
        client: Client,
        heartbeat_client: Client,
        observation_client: Option<Client>,
    ) -> Self {
        Self {
            client: Mutex::new(client),
            heartbeat_client: Some(Mutex::new(heartbeat_client)),
            observation_client: observation_client.map(Mutex::new),
            control_signals: JobControlSignals::default(),
        }
    }

    pub(crate) fn register_control_signal(
        &self,
        job_id: &str,
        signal: &Arc<AtomicBool>,
    ) -> Result<Weak<AtomicBool>, JobQueueError> {
        self.control_signals.register(job_id, signal)
    }

    pub(crate) fn unregister_control_signal(&self, job_id: &str, signal: &Weak<AtomicBool>) {
        self.control_signals.unregister(job_id, signal);
    }

    fn signal_control_change(&self, job_id: &str) {
        let _ = self.control_signals.signal(job_id);
    }

    pub fn enqueue(
        &self,
        mut job: JobRecord,
        now_unix_ms: u64,
    ) -> Result<JobRecord, JobQueueError> {
        job.validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        if job.state != JobState::Created
            || job.current_step_id.is_some()
            || job.steps.iter().any(|step| {
                step.checkpoint_ref.as_deref().is_some_and(is_reserved_effect_reference)
            })
        {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        job.state = JobState::Queued;
        job.updated_at_unix_ms = now_unix_ms;
        job.revision = increment(job.revision)?;
        job.validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let value = job_value(&job)?;
        let revision = i64_from_u64(job.revision)?;
        let now = i64_from_u64(now_unix_ms)?;
        let created = i64_from_u64(job.created_at_unix_ms)?;
        self.client()?
            .execute(
                "INSERT INTO yichen_jobs.queue
                 (job_id, workspace_id, state, record_json, revision, available_at_unix_ms,
                  lease_owner, lease_expires_at_unix_ms, created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1, $2, 'queued', $3, $4, $5, NULL, NULL, $6, $5)",
                &[
                    &job.job_id,
                    &job.workspace_id,
                    &value,
                    &revision,
                    &now,
                    &created,
                ],
            )
            .map_err(|error| {
                if error.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION) {
                    JobQueueError::new(JobQueueErrorKind::DuplicateJob)
                } else {
                    JobQueueError::new(JobQueueErrorKind::StorageUnavailable)
                }
            })?;
        Ok(job)
    }

    pub fn claim(
        &self,
        worker_id: &str,
        now_unix_ms: u64,
        limits: &JobQueueLimits,
    ) -> Result<Option<JobLease>, JobQueueError> {
        self.claim_selected(worker_id, now_unix_ms, limits, None)
    }

    /// Selects only this executor's next pending operation before creating a
    /// lease. Unsupported rows remain untouched and do not hide later jobs.
    pub fn claim_supported(
        &self,
        worker_id: &str,
        now_unix_ms: u64,
        limits: &JobQueueLimits,
        supported_operations: &[String],
    ) -> Result<Option<JobLease>, JobQueueError> {
        validate_worker(worker_id)?;
        limits
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        validate_supported_operations(supported_operations)?;
        if supported_operations.is_empty() {
            return Ok(None);
        }
        self.claim_selected(worker_id, now_unix_ms, limits, Some(supported_operations))
    }

    fn claim_selected(
        &self,
        worker_id: &str,
        now_unix_ms: u64,
        limits: &JobQueueLimits,
        supported_operations: Option<&[String]>,
    ) -> Result<Option<JobLease>, JobQueueError> {
        validate_worker(worker_id)?;
        limits
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        self.recover_expired(now_unix_ms)?;
        let now = i64_from_u64(now_unix_ms)?;
        let expires_at = now_unix_ms
            .checked_add(limits.lease_duration_ms)
            .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let expires = i64_from_u64(expires_at)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        transaction
            .query_one("SELECT pg_advisory_xact_lock(73492301)", &[])
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let active: i64 = transaction
            .query_one(
                "SELECT count(*) FROM yichen_jobs.queue
                 WHERE state = 'running' AND lease_expires_at_unix_ms > $1",
                &[&now],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .get(0);
        if active >= i64::from(limits.max_concurrent) {
            transaction
                .commit()
                .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
            return Ok(None);
        }
        let row = if let Some(supported) = supported_operations {
            transaction.query_opt(CLAIM_SUPPORTED_SQL, &[&now, &supported])
        } else {
            transaction.query_opt(
                "SELECT job_id, record_json, revision FROM yichen_jobs.queue
                 WHERE state = 'queued' AND available_at_unix_ms <= $1
                 ORDER BY available_at_unix_ms, created_at_unix_ms, job_id
                 FOR UPDATE SKIP LOCKED LIMIT 1",
                &[&now],
            )
        }
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let Some(row) = row else {
            transaction
                .commit()
                .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
            return Ok(None);
        };
        let job_id: String = row.get("job_id");
        let expected_revision: i64 = row.get("revision");
        let mut job = parse_job(row.get("record_json"))?;
        if supported_operations.is_some_and(|supported| !next_step_supported(&job, supported)) {
            return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity));
        }
        claim_next_step(&mut job, now_unix_ms)?;
        update_claimed(
            &mut transaction,
            &job_id,
            expected_revision,
            worker_id,
            expires,
            &job,
            now,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let lease = JobLease {
            worker_id: worker_id.to_owned(),
            lease_expires_at_unix_ms: expires_at,
            job,
        };
        lease
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
        Ok(Some(lease))
    }

    pub fn renew_lease(
        &self,
        job_id: &str,
        worker_id: &str,
        expected_revision: u64,
        now_unix_ms: u64,
        lease_duration_ms: u64,
    ) -> Result<u64, JobQueueError> {
        validate_worker(worker_id)?;
        if !(1_000..=600_000).contains(&lease_duration_ms) {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        let expires_at = now_unix_ms
            .checked_add(lease_duration_ms)
            .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let expected = i64_from_u64(expected_revision)?;
        let now = i64_from_u64(now_unix_ms)?;
        let expires = i64_from_u64(expires_at)?;
        let updated = self
            .client()?
            .execute(
                "UPDATE yichen_jobs.queue SET lease_expires_at_unix_ms = $4
                 WHERE job_id = $1 AND lease_owner = $2 AND revision = $3
                   AND state = 'running' AND lease_expires_at_unix_ms > $5",
                &[&job_id, &worker_id, &expected, &expires, &now],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        if updated == 1 {
            Ok(expires_at)
        } else {
            Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected))
        }
    }

    /// Extends an actively owned lease without coupling the heartbeat to the
    /// mutable job revision. Step safe-points may advance that revision while a
    /// long-running handler is still executing, but the lease owner remains the
    /// authority for the same in-flight execution.
    pub fn heartbeat_lease(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        lease_duration_ms: u64,
    ) -> Result<u64, JobQueueError> {
        validate_worker(worker_id)?;
        if !(1_000..=600_000).contains(&lease_duration_ms) {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        let expires_at = now_unix_ms
            .checked_add(lease_duration_ms)
            .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let now = i64_from_u64(now_unix_ms)?;
        let expires = i64_from_u64(expires_at)?;
        let updated = self
            .heartbeat_client()?
            .execute(
                "UPDATE yichen_jobs.queue SET lease_expires_at_unix_ms = $3
                 WHERE job_id = $1 AND lease_owner = $2
                   AND state = 'running' AND lease_expires_at_unix_ms > $4",
                &[&job_id, &worker_id, &expires, &now],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        if updated == 1 {
            Ok(expires_at)
        } else {
            Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected))
        }
    }

    /// Read-only ownership fence for callers about to perform a business
    /// commit outside the queue transaction.
    pub fn assert_owned_lease(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), JobQueueError> {
        validate_worker(worker_id)?;
        let now = i64_from_u64(now_unix_ms)?;
        let owned = self
            .heartbeat_client()?
            .query_opt(
                "SELECT 1
                 FROM yichen_jobs.queue
                 WHERE job_id = $1 AND lease_owner = $2
                   AND state = 'running' AND lease_expires_at_unix_ms > $3",
                &[&job_id, &worker_id, &now],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .is_some();
        if owned {
            Ok(())
        } else {
            Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected))
        }
    }

    pub fn assert_owned_step_lease(
        &self,
        job_id: &str,
        worker_id: &str,
        step_id: &str,
        attempt: u32,
        now_unix_ms: u64,
    ) -> Result<(), JobQueueError> {
        validate_worker(worker_id)?;
        if step_id.is_empty() || attempt == 0 {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        let now = i64_from_u64(now_unix_ms)?;
        let row = self
            .client()?
            .query_opt(
                "SELECT record_json FROM yichen_jobs.queue
                 WHERE job_id = $1 AND lease_owner = $2
                   AND state = 'running'
                   AND lease_expires_at_unix_ms > GREATEST(
                       $3,
                       floor(extract(epoch from clock_timestamp()) * 1000)::bigint
                   )",
                &[&job_id, &worker_id, &now],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::LeaseRejected))?;
        let job = parse_job(row.get("record_json"))?;
        let step = job
            .current_step_id
            .as_deref()
            .filter(|current| *current == step_id)
            .and_then(|current| job.steps.iter().find(|step| step.step_id == current))
            .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::LeaseRejected))?;
        if job.job_id == job_id
            && job.state == JobState::Running
            && step.state == JobStepState::Running
            && step.attempt == attempt
        {
            Ok(())
        } else {
            Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected))
        }
    }

    /// Holds a shared lock on the owned queue row while a short external
    /// checkpoint write is performed. Lease takeover cannot pass this fence
    /// until the operation returns and the transaction releases the row.
    pub fn with_owned_lease_fence<T>(
        &self,
        job_id: &str,
        worker_id: &str,
        step_id: &str,
        attempt: u32,
        now_unix_ms: u64,
        operation: impl FnOnce() -> T,
    ) -> Result<T, JobQueueError> {
        self.with_owned_checkpoint_fence(job_id, worker_id, step_id, attempt, now_unix_ms, false, operation)
    }

    /// Records an already admitted effect's recovery identity without admitting
    /// another effect after a cancellation request. The original lease is required.
    pub fn with_owned_recovery_checkpoint_fence<T>(
        &self,
        job_id: &str,
        worker_id: &str,
        step_id: &str,
        attempt: u32,
        now_unix_ms: u64,
        operation: impl FnOnce() -> T,
    ) -> Result<T, JobQueueError> {
        self.with_owned_checkpoint_fence(job_id, worker_id, step_id, attempt, now_unix_ms, true, operation)
    }

    fn with_owned_checkpoint_fence<T>(
        &self,
        job_id: &str,
        worker_id: &str,
        step_id: &str,
        attempt: u32,
        now_unix_ms: u64,
        recovery_only: bool,
        operation: impl FnOnce() -> T,
    ) -> Result<T, JobQueueError> {
        validate_worker(worker_id)?;
        if step_id.is_empty() || attempt == 0 {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        let now = i64_from_u64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let row = transaction
            .query_opt(
                "SELECT record_json, lease_expires_at_unix_ms
                 FROM yichen_jobs.queue
                 WHERE job_id = $1 AND lease_owner = $2
                   AND state = 'running'
                 FOR SHARE",
                &[&job_id, &worker_id],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::LeaseRejected))?;
        let database_now: i64 = transaction
            .query_one(
                "SELECT floor(extract(epoch from clock_timestamp()) * 1000)::bigint AS now_unix_ms",
                &[],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .get("now_unix_ms");
        let lease_expires_at_unix_ms: i64 = row.get("lease_expires_at_unix_ms");
        if lease_expires_at_unix_ms <= now.max(database_now) {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        let job = parse_job(row.get("record_json"))?;
        let current_step = job
            .current_step_id
            .as_deref()
            .filter(|current| *current == step_id)
            .and_then(|current| job.steps.iter().find(|step| step.step_id == current));
        if job.job_id != job_id
            || !(job.state == JobState::Running
                || (recovery_only && matches!(job.state, JobState::PauseRequested | JobState::CancelRequested)))
            || current_step
                .is_none_or(|step| step.state != JobStepState::Running || step.attempt != attempt)
        {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        let output = operation();
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(output)
    }

    pub(crate) fn update_effect_dispatch(
        &self,
        job_id: &str,
        worker_id: &str,
        step_id: &str,
        attempt: u32,
        now_unix_ms: u64,
        transition: EffectDispatchTransition<'_>,
    ) -> Result<JobRecord, JobQueueError> {
        validate_worker(worker_id)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision, expires_at) =
            lock_owned_running(&mut transaction, job_id, worker_id, now_unix_ms)?;
        let now = require_current_database_lease(
            &mut transaction, expires_at, now_unix_ms.max(job.updated_at_unix_ms),
        )?;
        if i64_from_u64(job.revision)? != stored_revision {
            return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity));
        }
        if job.job_id != job_id
            || job.current_step_id.as_deref() != Some(step_id)
            || !matches!(job.state, JobState::Running | JobState::PauseRequested | JobState::CancelRequested)
        {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        let state = job.state;
        let step = current_step_mut(&mut job)?;
        if step.state != JobStepState::Running || attempt == 0 || step.attempt != attempt {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        let recoverable = replayable_effect_origin(step);
        let dispatched = dispatched_effect_origin(step);
        let update = match transition {
            EffectDispatchTransition::Bind { binding, minimum_revision } if state == JobState::Running => {
                if !valid_effect_binding(binding) || minimum_revision == Some(0) {
                    return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
                }
                match recoverable {
                    Some(EffectOrigin::Idempotent) => {
                        Some(EffectOrigin::Checkpoint(EffectCheckpoint {
                            binding,
                            minimum_revision,
                        }).restored())
                    }
                    Some(EffectOrigin::Checkpoint(checkpoint)) if checkpoint.binding == binding
                        && minimum_revision.is_none_or(|revision| checkpoint.minimum_revision == Some(revision)) =>
                    {
                        None
                    }
                    _ => return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition)),
                }
            }
            EffectDispatchTransition::Begin if state == JobState::Running => Some(
                recoverable.ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidTransition))?.pending(),
            ),
            EffectDispatchTransition::Finish => Some(
                dispatched.ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidTransition))?.restored(),
            ),
            EffectDispatchTransition::FinishAt(revision) => {
                if revision == 0 {
                    return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
                }
                let Some(EffectOrigin::Checkpoint(mut checkpoint)) = dispatched else {
                    return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition));
                };
                if checkpoint.minimum_revision.is_some_and(|previous| revision <= previous) {
                    return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition));
                }
                checkpoint.minimum_revision = Some(revision);
                Some(EffectOrigin::Checkpoint(checkpoint).restored())
            }
            EffectDispatchTransition::Hold if dispatched.is_some() => None,
            EffectDispatchTransition::Hold => Some(
                recoverable.ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidTransition))?.pending(),
            ),
            _ => return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition)),
        };
        if let Some((policy, checkpoint_ref)) = update {
            step.replay_policy = policy;
            step.checkpoint_ref = checkpoint_ref;
        } else if matches!(transition, EffectDispatchTransition::Bind { .. }) {
            // Rebinding the same request must not erase its minimum revision.
            transaction
                .commit()
                .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
            return Ok(job);
        }
        let lease = if matches!(transition, EffectDispatchTransition::Hold) {
            mark_interrupted(&mut job, now)?;
            LeaseUpdate::Clear
        } else {
            touch(&mut job, now)?;
            LeaseUpdate::Keep
        };
        update_record(&mut transaction, job_id, stored_revision, &job, "running", now, lease)?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(job)
    }

    pub fn get(&self, job_id: &str) -> Result<Option<JobRecord>, JobQueueError> {
        let row = self
            .client()?
            .query_opt(
                "SELECT record_json FROM yichen_jobs.queue WHERE job_id = $1",
                &[&job_id],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        row.map(|row| parse_job(row.get("record_json"))).transpose()
    }

    /// Explicitly retries one replayable failed Xingshi step after an operator
    /// or model/configuration correction. Completed steps and checkpoints stay
    /// untouched.
    pub fn retry_failed_xingshi_formal(
        &self,
        job_id: &str,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<JobRecord, JobQueueError> {
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision) = lock_job(&mut transaction, job_id)?;
        require_revision(stored_revision, expected_revision)?;
        prepare_failed_xingshi_formal_replay(&mut job, now_unix_ms)?;
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            "queued",
            now_unix_ms,
            LeaseUpdate::Clear,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(job)
    }

    pub fn list(&self, limit: u32) -> Result<Vec<JobRecord>, JobQueueError> {
        if limit == 0 || limit > 500 {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        self.client()?
            .query(
                "SELECT record_json FROM yichen_jobs.queue
                 ORDER BY updated_at_unix_ms DESC, job_id LIMIT $1",
                &[&i64::from(limit)],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .into_iter()
            .map(|row| parse_job(row.get("record_json")))
            .collect()
    }

    /// Lists jobs only when the queue client is immediately available.
    ///
    /// Status surfaces must not wait behind an unrelated long-running queue
    /// operation. Mutating queue operations continue to use the blocking lock.
    pub fn try_list(&self, limit: u32) -> Result<Vec<JobRecord>, JobQueueError> {
        if limit == 0 || limit > 500 {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        self.try_client()?
            .query(
                "SELECT record_json FROM yichen_jobs.queue
                 ORDER BY updated_at_unix_ms DESC, job_id LIMIT $1",
                &[&i64::from(limit)],
            )
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
            .into_iter()
            .map(|row| parse_job(row.get("record_json")))
            .collect()
    }

    /// Status reads use an independent, bounded read-only transaction, never
    /// the queue mutation or heartbeat connection.
    pub fn observe_list(&self, limit: u32) -> Result<Vec<JobRecord>, JobObservationError> {
        if limit == 0 || limit > 500 {
            return Err(JobObservationError::InvalidRequest);
        }
        let client = self
            .observation_client
            .as_ref()
            .ok_or(JobObservationError::Unavailable)?;
        let mut client = client.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => JobObservationError::Busy,
            TryLockError::Poisoned(_) => JobObservationError::Unavailable,
        })?;
        let mut transaction = client
            .build_transaction()
            .read_only(true)
            .start()
            .map_err(observation_database_error)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout = '150ms'; SET LOCAL lock_timeout = '5ms';")
            .map_err(observation_database_error)?;
        let rows = transaction
            .query(
                "SELECT record_json FROM yichen_jobs.queue
             ORDER BY updated_at_unix_ms DESC, job_id LIMIT $1",
                &[&i64::from(limit)],
            )
            .map_err(observation_database_error)?;
        transaction.commit().map_err(observation_database_error)?;
        rows.into_iter()
            .map(|row| {
                parse_job(row.get("record_json")).map_err(|_| JobObservationError::Integrity)
            })
            .collect()
    }

    pub fn request_pause(
        &self,
        job_id: &str,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<JobRecord, JobQueueError> {
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision) = lock_job(&mut transaction, job_id)?;
        require_revision(stored_revision, expected_revision)?;
        if job.state != JobState::Running {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition));
        }
        job.state = JobState::PauseRequested;
        touch(&mut job, now_unix_ms)?;
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            "running",
            now_unix_ms,
            LeaseUpdate::Keep,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        self.signal_control_change(job_id);
        Ok(job)
    }

    pub fn resume(
        &self,
        job_id: &str,
        expected_revision: u64,
        now_unix_ms: u64,
    ) -> Result<JobRecord, JobQueueError> {
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision) = lock_job(&mut transaction, job_id)?;
        require_revision(stored_revision, expected_revision)?;
        match job.state {
            JobState::Paused => {
                current_step_mut(&mut job)?.state = JobStepState::Pending;
                job.current_step_id = None;
                job.state = JobState::Queued;
            }
            JobState::Interrupted if can_resume_interrupted_pause(&job) => {
                requeue_interrupted(&mut job, now_unix_ms)?;
            }
            _ => return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition)),
        }
        touch(&mut job, now_unix_ms)?;
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            "queued",
            now_unix_ms,
            LeaseUpdate::Clear,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(job)
    }

    pub fn request_cancel(
        &self,
        job_id: &str,
        expected_revision: u64,
        cancellation: JobCancellation,
        now_unix_ms: u64,
    ) -> Result<JobRecord, JobQueueError> {
        cancellation
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision) = lock_job(&mut transaction, job_id)?;
        require_revision(stored_revision, expected_revision)?;
        job.cancellation = Some(cancellation);
        let (state, lease) = match job.state {
            JobState::Queued => {
                cancel_pending(&mut job, now_unix_ms)?;
                ("cancelled", LeaseUpdate::Clear)
            }
            JobState::Running | JobState::PauseRequested => {
                job.state = JobState::CancelRequested;
                touch(&mut job, now_unix_ms)?;
                ("running", LeaseUpdate::Keep)
            }
            JobState::Paused => {
                cancel_active(&mut job, now_unix_ms)?;
                ("cancelled", LeaseUpdate::Clear)
            }
            _ => return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition)),
        };
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            state,
            now_unix_ms,
            lease,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        if job.state == JobState::CancelRequested {
            self.signal_control_change(job_id);
        }
        Ok(job)
    }

    pub fn safe_point(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        lease_duration_ms: u64,
        progress: TaskProgress,
        checkpoint_ref: Option<String>,
    ) -> Result<JobRecord, JobQueueError> {
        self.safe_point_for_step(
            job_id, worker_id, now_unix_ms, lease_duration_ms, progress, checkpoint_ref, None,
        )
    }

    pub(crate) fn safe_point_for_step(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        lease_duration_ms: u64,
        progress: TaskProgress,
        checkpoint_ref: Option<String>,
        owned_step: Option<(&str, u32)>,
    ) -> Result<JobRecord, JobQueueError> {
        validate_worker(worker_id)?;
        progress
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        if !(1_000..=600_000).contains(&lease_duration_ms) {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision, expires_at) =
            lock_owned_running(&mut transaction, job_id, worker_id, now_unix_ms)?;
        let step = current_step_mut(&mut job)?;
        let marked = has_effect_dispatch_marker(step);
        let bound = read_effect_checkpoint(step).is_some();
        if (marked || bound)
            && owned_step.is_none_or(|(step_id, attempt)| {
                step.step_id != step_id || step.attempt != attempt || step.state != JobStepState::Running
            })
        {
            return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
        }
        if let Some(proposed) = checkpoint_ref.as_deref() {
            if bound {
                if step.checkpoint_ref.as_deref() != Some(proposed) {
                    return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
                }
            } else if is_reserved_effect_reference(proposed)
                || step.replay_policy != JobStepReplayPolicy::Checkpointed
            {
                return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
            }
        }
        let now_unix_ms = if marked || bound {
            if job.job_id != job_id || i64_from_u64(job.revision)? != stored_revision {
                return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity));
            }
            require_current_database_lease(
                &mut transaction, expires_at, now_unix_ms.max(job.updated_at_unix_ms),
            )?
        } else {
            now_unix_ms
        };
        let (state, lease) = if marked
            && matches!(job.state, JobState::PauseRequested | JobState::CancelRequested)
        {
            mark_interrupted(&mut job, now_unix_ms)?;
            ("running", LeaseUpdate::Clear)
        } else {
            let step = current_step_mut(&mut job)?;
            step.progress = progress.clone();
            if checkpoint_ref.is_some() {
                step.checkpoint_ref = checkpoint_ref;
            }
            job.progress = progress;
            match job.state {
                JobState::Running => {
                    let expires = now_unix_ms
                        .checked_add(lease_duration_ms)
                        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
                    touch(&mut job, now_unix_ms)?;
                    ("running", LeaseUpdate::Set(worker_id, expires))
                }
                JobState::PauseRequested => {
                    current_step_mut(&mut job)?.state = JobStepState::Paused;
                    job.state = JobState::Paused;
                    touch(&mut job, now_unix_ms)?;
                    ("paused", LeaseUpdate::Clear)
                }
                JobState::CancelRequested => {
                    cancel_active(&mut job, now_unix_ms)?;
                    ("cancelled", LeaseUpdate::Clear)
                }
                _ => return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity)),
            }
        };
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            state,
            now_unix_ms,
            lease,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(job)
    }

    pub fn complete_step(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        progress: TaskProgress,
    ) -> Result<JobRecord, JobQueueError> {
        self.complete_step_inner(job_id, worker_id, now_unix_ms, progress, false)
    }

    /// Opt-in completion for handlers that must not lose an accepted cancellation
    /// between their final safe point and the queue transaction.
    pub fn complete_step_preserving_cancellation(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        progress: TaskProgress,
    ) -> Result<JobRecord, JobQueueError> {
        self.complete_step_inner(job_id, worker_id, now_unix_ms, progress, true)
    }

    fn complete_step_inner(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        progress: TaskProgress,
        preserve_cancellation: bool,
    ) -> Result<JobRecord, JobQueueError> {
        validate_worker(worker_id)?;
        progress
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision, expires_at) =
            lock_owned_running(&mut transaction, job_id, worker_id, now_unix_ms)?;
        let state = if has_pending_effect_dispatch(&job) {
            let now = require_current_database_lease(
                &mut transaction, expires_at, now_unix_ms.max(job.updated_at_unix_ms),
            )?;
            mark_interrupted(&mut job, now)?;
            "running"
        } else {
            complete_active_step_record(&mut job, progress, now_unix_ms, preserve_cancellation)?
        };
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            state,
            job.updated_at_unix_ms,
            LeaseUpdate::Clear,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(job)
    }

    pub fn fail_step(
        &self,
        job_id: &str,
        worker_id: &str,
        now_unix_ms: u64,
        error: ErrorEnvelope,
        retry_at_unix_ms: Option<u64>,
    ) -> Result<JobRecord, JobQueueError> {
        validate_worker(worker_id)?;
        error
            .validate()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let (mut job, stored_revision, expires_at) =
            lock_owned_running(&mut transaction, job_id, worker_id, now_unix_ms)?;
        if error.trace_id != job.trace.trace_id {
            return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
        }
        let (state, available, lease) = if has_pending_effect_dispatch(&job) {
            let now = require_current_database_lease(
                &mut transaction, expires_at, now_unix_ms.max(job.updated_at_unix_ms),
            )?;
            mark_interrupted(&mut job, now)?;
            ("running", now, LeaseUpdate::Clear)
        } else if job.state == JobState::CancelRequested {
            cancel_active(&mut job, now_unix_ms)?;
            ("cancelled", now_unix_ms, LeaseUpdate::Clear)
        } else {
            let retry = {
                let step = current_step_mut(&mut job)?;
                retry_at_unix_ms.is_some()
                    && error.retryability == Retryability::Automatic
                    && step.replay_policy != JobStepReplayPolicy::NonReplayable
                    && step.attempt < step.max_attempts
            };
            if retry {
                let step = current_step_mut(&mut job)?;
                step.state = JobStepState::Pending;
                step.started_at_unix_ms = None;
                job.current_step_id = None;
                job.state = JobState::Queued;
                touch(&mut job, now_unix_ms)?;
                (
                    "queued",
                    retry_at_unix_ms.unwrap_or(now_unix_ms),
                    LeaseUpdate::Clear,
                )
            } else {
                let step = current_step_mut(&mut job)?;
                step.state = JobStepState::Failed;
                step.error = Some(error.clone());
                step.finished_at_unix_ms = Some(now_unix_ms);
                job.current_step_id = None;
                job.state = JobState::Failed;
                job.error = Some(error);
                touch(&mut job, now_unix_ms)?;
                ("failed", now_unix_ms, LeaseUpdate::Clear)
            }
        };
        update_record(
            &mut transaction,
            job_id,
            stored_revision,
            &job,
            state,
            available,
            lease,
        )?;
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(job)
    }

    pub fn recover_startup(&self, now_unix_ms: u64) -> Result<JobRecoverySummary, JobQueueError> {
        self.recover(now_unix_ms, true)
    }

    pub fn recover_expired(&self, now_unix_ms: u64) -> Result<JobRecoverySummary, JobQueueError> {
        self.recover(now_unix_ms, false)
    }

    fn recover(
        &self,
        now_unix_ms: u64,
        all_running: bool,
    ) -> Result<JobRecoverySummary, JobQueueError> {
        let now = i64_from_u64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client
            .transaction()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        let rows = recovery_rows(&mut transaction, now, all_running)?;
        let mut summary = JobRecoverySummary {
            inspected: 0,
            requeued: 0,
            failed: 0,
        };
        for row in rows {
            summary.inspected = summary.inspected.saturating_add(1);
            let job_id: String = row.get("job_id");
            let expected_revision: i64 = row.get("revision");
            let mut job = parse_job(row.get("record_json"))?;
            let has_control_intent = match job.state {
                JobState::Running => false,
                JobState::PauseRequested | JobState::CancelRequested => true,
                _ => return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity)),
            };
            mark_interrupted(&mut job, now_unix_ms)?;
            // Losing the worker is not a safe-point acknowledgement. Retain
            // the original attempt and its evidence without an executable lease.
            if !has_control_intent && !has_pending_effect_dispatch(&job) {
                if replay_available(&job) {
                    requeue_interrupted(&mut job, now_unix_ms)?;
                    summary.requeued = summary.requeued.saturating_add(1);
                } else {
                    fail_interrupted(&mut job, now_unix_ms)?;
                    summary.failed = summary.failed.saturating_add(1);
                }
            }
            update_recovered(&mut transaction, &job_id, expected_revision, &job, now)?;
        }
        transaction
            .commit()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
        Ok(summary)
    }

    fn client(&self) -> Result<std::sync::MutexGuard<'_, Client>, JobQueueError> {
        self.client
            .lock()
            .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))
    }

    fn heartbeat_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, JobQueueError> {
        match self.heartbeat_client.as_ref() {
            Some(client) => client
                .lock()
                .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable)),
            None => self.client(),
        }
    }

    fn try_client(&self) -> Result<std::sync::MutexGuard<'_, Client>, JobQueueError> {
        try_lock_storage(&self.client)
    }
}

fn try_lock_storage<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, JobQueueError> {
    match mutex.try_lock() {
        Ok(value) => Ok(value),
        Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => {
            Err(JobQueueError::new(JobQueueErrorKind::StorageUnavailable))
        }
    }
}

fn observation_database_error(error: postgres::Error) -> JobObservationError {
    match error.code() {
        Some(&postgres::error::SqlState::QUERY_CANCELED)
        | Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE) => JobObservationError::TimedOut,
        _ => JobObservationError::Unavailable,
    }
}

fn recovery_rows(
    transaction: &mut Transaction<'_>,
    now: i64,
    all_running: bool,
) -> Result<Vec<postgres::Row>, JobQueueError> {
    if all_running {
        transaction.query(
            "SELECT job_id, record_json, revision FROM yichen_jobs.queue
             WHERE state = 'running' AND NOT (
                 lease_owner IS NULL AND record_json->>'state' IS NOT DISTINCT FROM 'interrupted'
             ) FOR UPDATE",
            &[],
        )
    } else {
        transaction.query(
            "SELECT job_id, record_json, revision FROM yichen_jobs.queue
             WHERE state = 'running' AND lease_expires_at_unix_ms <= $1
             FOR UPDATE SKIP LOCKED",
            &[&now],
        )
    }
    .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))
}

enum LeaseUpdate<'a> {
    Keep,
    Clear,
    Set(&'a str, u64),
}

fn lock_job(
    transaction: &mut Transaction<'_>,
    job_id: &str,
) -> Result<(JobRecord, i64), JobQueueError> {
    let row = transaction
        .query_opt(
            "SELECT record_json, revision FROM yichen_jobs.queue
             WHERE job_id = $1 FOR UPDATE",
            &[&job_id],
        )
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
    Ok((parse_job(row.get("record_json"))?, row.get("revision")))
}

fn lock_owned_running(
    transaction: &mut Transaction<'_>,
    job_id: &str,
    worker_id: &str,
    now_unix_ms: u64,
) -> Result<(JobRecord, i64, i64), JobQueueError> {
    let now = i64_from_u64(now_unix_ms)?;
    let row = transaction
        .query_opt(
            "SELECT record_json, revision, lease_expires_at_unix_ms FROM yichen_jobs.queue
             WHERE job_id = $1 AND lease_owner = $2 AND state = 'running'
               AND lease_expires_at_unix_ms > $3 FOR UPDATE",
            &[&job_id, &worker_id, &now],
        )
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::LeaseRejected))?;
    Ok((
        parse_job(row.get("record_json"))?,
        row.get("revision"),
        row.get("lease_expires_at_unix_ms"),
    ))
}

fn require_current_database_lease(
    transaction: &mut Transaction<'_>,
    expires_at: i64,
    now_unix_ms: u64,
) -> Result<u64, JobQueueError> {
    // Check the clock after obtaining the row lock, not before a lock wait.
    let database_now: i64 = transaction
        .query_one("SELECT floor(extract(epoch from clock_timestamp()) * 1000)::bigint", &[])
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?
        .get(0);
    let now = now_unix_ms.max(u64::try_from(database_now).unwrap_or(0));
    if expires_at <= i64_from_u64(now)? {
        return Err(JobQueueError::new(JobQueueErrorKind::LeaseRejected));
    }
    Ok(now)
}

fn require_revision(stored: i64, expected: u64) -> Result<(), JobQueueError> {
    if stored == i64_from_u64(expected)? {
        Ok(())
    } else {
        Err(JobQueueError::new(JobQueueErrorKind::RevisionConflict))
    }
}

fn update_record(
    transaction: &mut Transaction<'_>,
    job_id: &str,
    stored_revision: i64,
    job: &JobRecord,
    state: &str,
    available_at_unix_ms: u64,
    lease: LeaseUpdate<'_>,
) -> Result<(), JobQueueError> {
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    let value = job_value(job)?;
    let revision = i64_from_u64(job.revision)?;
    let available = i64_from_u64(available_at_unix_ms)?;
    let updated = match lease {
        LeaseUpdate::Keep => transaction.execute(
            "UPDATE yichen_jobs.queue SET state = $2, record_json = $3, revision = $4,
             available_at_unix_ms = $5, updated_at_unix_ms = $6
             WHERE job_id = $1 AND revision = $7",
            &[
                &job_id,
                &state,
                &value,
                &revision,
                &available,
                &i64_from_u64(job.updated_at_unix_ms)?,
                &stored_revision,
            ],
        ),
        LeaseUpdate::Clear => transaction.execute(
            "UPDATE yichen_jobs.queue SET state = $2, record_json = $3, revision = $4,
             available_at_unix_ms = $5, lease_owner = NULL,
             lease_expires_at_unix_ms = NULL, updated_at_unix_ms = $6
             WHERE job_id = $1 AND revision = $7",
            &[
                &job_id,
                &state,
                &value,
                &revision,
                &available,
                &i64_from_u64(job.updated_at_unix_ms)?,
                &stored_revision,
            ],
        ),
        LeaseUpdate::Set(worker_id, expires_at) => transaction.execute(
            "UPDATE yichen_jobs.queue SET state = $2, record_json = $3, revision = $4,
             available_at_unix_ms = $5, lease_owner = $6,
             lease_expires_at_unix_ms = $7, updated_at_unix_ms = $8
             WHERE job_id = $1 AND revision = $9",
            &[
                &job_id,
                &state,
                &value,
                &revision,
                &available,
                &worker_id,
                &i64_from_u64(expires_at)?,
                &i64_from_u64(job.updated_at_unix_ms)?,
                &stored_revision,
            ],
        ),
    }
    .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
    updated_one(updated)
}

fn touch(job: &mut JobRecord, now_unix_ms: u64) -> Result<(), JobQueueError> {
    job.updated_at_unix_ms = now_unix_ms;
    job.revision = increment(job.revision)?;
    Ok(())
}

fn cancel_pending(job: &mut JobRecord, now_unix_ms: u64) -> Result<(), JobQueueError> {
    for step in &mut job.steps {
        if step.state == JobStepState::Pending {
            step.state = JobStepState::Skipped;
            step.finished_at_unix_ms = Some(now_unix_ms);
        }
    }
    job.current_step_id = None;
    job.state = JobState::Cancelled;
    touch(job, now_unix_ms)
}

fn cancel_active(job: &mut JobRecord, now_unix_ms: u64) -> Result<(), JobQueueError> {
    let current_id = job
        .current_step_id
        .clone()
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    for step in &mut job.steps {
        if step.step_id == current_id {
            step.state = JobStepState::Cancelled;
            step.error = None;
            step.finished_at_unix_ms = Some(now_unix_ms);
        } else if step.state == JobStepState::Pending {
            step.state = JobStepState::Skipped;
            step.finished_at_unix_ms = Some(now_unix_ms);
        }
    }
    job.current_step_id = None;
    job.state = JobState::Cancelled;
    touch(job, now_unix_ms)
}

fn complete_active_step_record(
    job: &mut JobRecord, progress: TaskProgress, now_unix_ms: u64, preserve_cancellation: bool,
) -> Result<&'static str, JobQueueError> {
    if !matches!(job.state, JobState::Running | JobState::PauseRequested | JobState::CancelRequested) {
        return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity));
    }
    let cancel_requested = preserve_cancellation && job.state == JobState::CancelRequested;
    let step = current_step_mut(job)?;
    step.state = JobStepState::Succeeded;
    step.progress = progress.clone();
    step.finished_at_unix_ms = Some(now_unix_ms);
    job.progress = progress;
    job.current_step_id = None;
    if cancel_requested {
        // The effect completed, but durable cancellation prevents its successors.
        cancel_pending(job, now_unix_ms)?;
        Ok("cancelled")
    } else {
        job.cancellation = None;
        let state = if job.steps.iter().any(|step| step.state == JobStepState::Pending) {
            job.state = JobState::Queued;
            "queued"
        } else {
            job.state = JobState::Succeeded;
            "succeeded"
        };
        touch(job, now_unix_ms)?;
        Ok(state)
    }
}

/// Finalizes one job after its worker has been stopped and joined.
///
/// This only owns the in-memory contract transition. Callers that persist the
/// result must update the JSON record, scalar state, revision, and lease in one
/// transaction. It must not be used while a worker can still hold a lease.
pub fn cancel_job_record_after_worker_stop(
    job: &mut JobRecord,
    cancellation: JobCancellation,
    now_unix_ms: u64,
) -> Result<StoppedJobCancellationDisposition, JobQueueError> {
    cancellation
        .validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))?;
    if matches!(
        job.state,
        JobState::Cancelled | JobState::Succeeded | JobState::Failed
    ) {
        return Ok(StoppedJobCancellationDisposition::PreservedTerminal);
    }
    if now_unix_ms < job.updated_at_unix_ms {
        return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition));
    }

    let current_step_id = job.current_step_id.clone();
    for step in &mut job.steps {
        if current_step_id.as_deref() == Some(step.step_id.as_str())
            && matches!(
                step.state,
                JobStepState::Running | JobStepState::Paused | JobStepState::Interrupted
            )
        {
            step.state = JobStepState::Cancelled;
            step.finished_at_unix_ms = Some(now_unix_ms);
        } else if step.state == JobStepState::Pending {
            step.state = JobStepState::Skipped;
            step.finished_at_unix_ms = Some(now_unix_ms);
        }
    }
    job.current_step_id = None;
    job.state = JobState::Cancelled;
    job.cancellation = Some(cancellation);
    job.error = None;
    touch(job, now_unix_ms)?;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    Ok(StoppedJobCancellationDisposition::Cancelled)
}

fn next_pending_step_index(job: &JobRecord) -> Option<usize> {
    job.steps.iter().position(|step| step.state == JobStepState::Pending)
}

fn next_step_supported(job: &JobRecord, supported: &[String]) -> bool {
    next_pending_step_index(job)
        .is_some_and(|index| supported.binary_search(&job.steps[index].operation).is_ok())
}

fn validate_supported_operations(operations: &[String]) -> Result<(), JobQueueError> {
    if operations.len() > 256
        || operations.iter().any(|operation| {
            crate::executor::validate_operation(operation).is_err()
        })
        || operations.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord));
    }
    Ok(())
}

fn claim_next_step(job: &mut JobRecord, now: u64) -> Result<(), JobQueueError> {
    let index = next_pending_step_index(job)
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    let step = &mut job.steps[index];
    if step.started_at_unix_ms.is_none() {
        if step.attempt >= step.max_attempts {
            return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity));
        }
        step.attempt += 1;
        step.started_at_unix_ms = Some(now);
    }
    step.state = JobStepState::Running;
    job.current_step_id = Some(step.step_id.clone());
    job.state = JobState::Running;
    job.updated_at_unix_ms = now;
    job.revision = increment(job.revision)?;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn prepare_failed_xingshi_formal_replay(
    job: &mut JobRecord,
    now_unix_ms: u64,
) -> Result<(), JobQueueError> {
    if job.state != JobState::Failed
        || !job.job_type.starts_with("xingshi.formal.")
        || job.current_step_id.is_some()
        || job.error.as_ref().is_none_or(|error| {
            !matches!(
                error.retryability,
                Retryability::Automatic | Retryability::Manual | Retryability::AfterCondition
            )
        })
    {
        return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition));
    }
    let failed = job
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.state == JobStepState::Failed)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let [failed_index] = failed.as_slice() else {
        return Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity));
    };
    let step = &mut job.steps[*failed_index];
    if step.replay_policy == JobStepReplayPolicy::NonReplayable
        || (step.replay_policy == JobStepReplayPolicy::Checkpointed
            && step.checkpoint_ref.is_none())
        || step.attempt >= 100
    {
        return Err(JobQueueError::new(JobQueueErrorKind::InvalidTransition));
    }
    step.max_attempts = step.max_attempts.max(step.attempt.saturating_add(1));
    step.state = JobStepState::Pending;
    step.error = None;
    step.started_at_unix_ms = None;
    step.finished_at_unix_ms = None;
    job.state = JobState::Queued;
    job.error = None;
    job.updated_at_unix_ms = now_unix_ms;
    job.revision = increment(job.revision)?;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn mark_interrupted(job: &mut JobRecord, now: u64) -> Result<(), JobQueueError> {
    let current = current_step_mut(job)?;
    current.state = JobStepState::Interrupted;
    current.finished_at_unix_ms = None;
    current.error = None;
    job.state = JobState::Interrupted;
    job.updated_at_unix_ms = now;
    job.revision = increment(job.revision)?;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn requeue_interrupted(job: &mut JobRecord, now: u64) -> Result<(), JobQueueError> {
    let current = current_step_mut(job)?;
    current.state = JobStepState::Pending;
    current.started_at_unix_ms = None;
    job.current_step_id = None;
    job.state = JobState::Queued;
    job.updated_at_unix_ms = now;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn fail_interrupted(job: &mut JobRecord, now: u64) -> Result<(), JobQueueError> {
    let error = ErrorEnvelope::new(
        "job.interrupted_non_replayable",
        ErrorCategory::Conflict,
        "error.job.interrupted_non_replayable",
        Retryability::Manual,
        ErrorSeverity::Warning,
        job.trace.trace_id.clone(),
    )
    .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    let current = current_step_mut(job)?;
    current.state = JobStepState::Failed;
    current.finished_at_unix_ms = Some(now);
    current.error = Some(error.clone());
    job.current_step_id = None;
    job.state = JobState::Failed;
    job.error = Some(error);
    job.updated_at_unix_ms = now;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn current_step_mut(job: &mut JobRecord) -> Result<&mut yichen_contracts::JobStep, JobQueueError> {
    let current = job
        .current_step_id
        .as_ref()
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    job.steps
        .iter_mut()
        .find(|step| &step.step_id == current)
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn update_claimed(
    transaction: &mut Transaction<'_>,
    job_id: &str,
    expected_revision: i64,
    worker_id: &str,
    expires: i64,
    job: &JobRecord,
    now: i64,
) -> Result<(), JobQueueError> {
    let value = job_value(job)?;
    let revision = i64_from_u64(job.revision)?;
    let updated = transaction
        .execute(
            "UPDATE yichen_jobs.queue
             SET state = 'running', record_json = $2, revision = $3,
                 lease_owner = $4, lease_expires_at_unix_ms = $5, updated_at_unix_ms = $6
             WHERE job_id = $1 AND revision = $7 AND state = 'queued'",
            &[
                &job_id,
                &value,
                &revision,
                &worker_id,
                &expires,
                &now,
                &expected_revision,
            ],
        )
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
    updated_one(updated)
}

fn update_recovered(
    transaction: &mut Transaction<'_>,
    job_id: &str,
    expected_revision: i64,
    job: &JobRecord,
    now: i64,
) -> Result<(), JobQueueError> {
    let value = job_value(job)?;
    let revision = i64_from_u64(job.revision)?;
    let state = persisted_state_name(job.state)?;
    let updated = transaction
        .execute(
            "UPDATE yichen_jobs.queue
             SET state = $2, record_json = $3, revision = $4, available_at_unix_ms = $5,
                 lease_owner = NULL, lease_expires_at_unix_ms = NULL, updated_at_unix_ms = $5
             WHERE job_id = $1 AND revision = $6 AND state = 'running'",
            &[&job_id, &state, &value, &revision, &now, &expected_revision],
        )
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageUnavailable))?;
    updated_one(updated)
}

fn updated_one(updated: u64) -> Result<(), JobQueueError> {
    if updated == 1 {
        Ok(())
    } else {
        Err(JobQueueError::new(JobQueueErrorKind::RevisionConflict))
    }
}

fn parse_job(value: serde_json::Value) -> Result<JobRecord, JobQueueError> {
    let job: JobRecord = serde_json::from_value(value)
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    job.validate()
        .map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))?;
    Ok(job)
}

fn job_value(job: &JobRecord) -> Result<serde_json::Value, JobQueueError> {
    serde_json::to_value(job).map_err(|_| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn persisted_state_name(state: JobState) -> Result<&'static str, JobQueueError> {
    match state {
        JobState::Queued => Ok("queued"),
        // Interrupted is an unresolved execution without a live lease. Keep
        // the existing scalar bucket used by business owners and old readers.
        JobState::Running | JobState::Interrupted => Ok("running"),
        JobState::Paused => Ok("paused"),
        JobState::Cancelled => Ok("cancelled"),
        JobState::Succeeded => Ok("succeeded"),
        JobState::Failed => Ok("failed"),
        JobState::Created
        | JobState::PauseRequested
        | JobState::CancelRequested => Err(JobQueueError::new(JobQueueErrorKind::StorageIntegrity)),
    }
}

/// Only an explicit resume may release a replayable pause. A dispatch
/// without an acknowledgement is not a pause even if it lacks cancellation.
#[must_use]
pub fn can_resume_interrupted_pause(job: &JobRecord) -> bool {
    !has_pending_effect_dispatch(job) && job.cancellation.is_none() && replay_available(job)
}

fn valid_effect_binding(binding: &str) -> bool {
    binding.len() == 64
        && binding.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_reserved_effect_reference(reference: &str) -> bool {
    [EFFECT_CHECKPOINT_MARKER, EFFECT_DISPATCH_MARKER].into_iter().any(|marker| {
        reference.strip_prefix(marker).is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('.'))
    })
}

fn parse_effect_checkpoint<'a>(reference: &'a str, marker: &str) -> Option<EffectCheckpoint<'a>> {
    let value = reference.strip_prefix(marker)?.strip_prefix('.')?;
    let (binding, minimum_revision) = match value.split_once('.') {
        Some((binding, revision)) => {
            if revision.is_empty() || revision.starts_with('0')
                || !revision.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            (binding, Some(revision.parse::<u64>().ok()?))
        }
        None => (value, None),
    };
    valid_effect_binding(binding).then_some(EffectCheckpoint { binding, minimum_revision })
}

fn read_effect_checkpoint(step: &JobStep) -> Option<EffectCheckpoint<'_>> {
    if step.replay_policy != JobStepReplayPolicy::Checkpointed {
        return None;
    }
    parse_effect_checkpoint(step.checkpoint_ref.as_deref()?, EFFECT_CHECKPOINT_MARKER)
}

/// Returns the stable request binding of a queue-owned effect checkpoint.
#[must_use]
pub fn effect_checkpoint_binding(step: &JobStep) -> Option<&str> {
    read_effect_checkpoint(step).map(|checkpoint| checkpoint.binding)
}

/// Returns the minimum durable checkpoint revision required for recovery.
#[must_use]
pub fn effect_checkpoint_revision(step: &JobStep) -> Option<u64> {
    read_effect_checkpoint(step)?.minimum_revision
}

fn replayable_effect_origin(step: &JobStep) -> Option<EffectOrigin<'_>> {
    if step.replay_policy == JobStepReplayPolicy::Idempotent && step.checkpoint_ref.is_none() {
        Some(EffectOrigin::Idempotent)
    } else {
        read_effect_checkpoint(step).map(EffectOrigin::Checkpoint)
    }
}

fn dispatched_effect_origin(step: &JobStep) -> Option<EffectOrigin<'_>> {
    if step.replay_policy != JobStepReplayPolicy::NonReplayable {
        return None;
    }
    let reference = step.checkpoint_ref.as_deref()?;
    if reference == EFFECT_DISPATCH_MARKER {
        Some(EffectOrigin::Idempotent)
    } else {
        parse_effect_checkpoint(reference, EFFECT_DISPATCH_MARKER).map(EffectOrigin::Checkpoint)
    }
}

fn has_effect_dispatch_marker(step: &JobStep) -> bool {
    dispatched_effect_origin(step).is_some()
}

/// Reports unresolved external dispatch, both while owned and on a durable hold.
#[must_use]
pub fn has_pending_effect_dispatch(job: &JobRecord) -> bool {
    job.current_step_id.as_deref().is_some_and(|current| {
        job.steps.iter().any(|step| step.step_id == current && has_effect_dispatch_marker(step))
    })
}

fn replay_available(job: &JobRecord) -> bool {
    matches!(
        classify_recovery(job),
        JobRecoveryDisposition::ResumeIdempotentStep | JobRecoveryDisposition::ResumeFromCheckpoint
    ) && retry_available(job)
}

fn retry_available(job: &JobRecord) -> bool {
    let Some(current) = &job.current_step_id else {
        return false;
    };
    job.steps
        .iter()
        .find(|step| &step.step_id == current)
        .is_some_and(|step| step.attempt < step.max_attempts)
}

fn validate_worker(worker_id: &str) -> Result<(), JobQueueError> {
    if worker_id.is_empty()
        || worker_id.len() > 128
        || !worker_id.is_ascii()
        || worker_id.chars().any(char::is_whitespace)
    {
        Err(JobQueueError::new(JobQueueErrorKind::InvalidRecord))
    } else {
        Ok(())
    }
}

fn increment(value: u64) -> Result<u64, JobQueueError> {
    value
        .checked_add(1)
        .ok_or_else(|| JobQueueError::new(JobQueueErrorKind::StorageIntegrity))
}

fn i64_from_u64(value: u64) -> Result<i64, JobQueueError> {
    i64::try_from(value).map_err(|_| JobQueueError::new(JobQueueErrorKind::InvalidRecord))
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{JobStep, TraceContext};

    use super::*;

    #[test]
    fn opted_in_completion_preserves_accepted_cancel_without_rewriting_effect_evidence() {
        let mut original = failed_formal_job(JobStepReplayPolicy::Checkpointed, Some("original"), Retryability::Manual);
        original.state = JobState::CancelRequested;
        original.error = None;
        original.current_step_id = Some(original.steps[0].step_id.clone());
        original.steps[0].state = JobStepState::Running;
        original.steps[0].error = None;
        original.steps[0].finished_at_unix_ms = None;
        original.cancellation = Some(JobCancellation { requested_by: "person".to_owned(),
            requested_at_unix_ms: 4, reason_key: Some("cancel.user".to_owned()) });
        let mut successor = original.steps[0].clone();
        successor.step_id = "next".to_owned();
        successor.state = JobStepState::Pending;
        successor.attempt = 0;
        successor.started_at_unix_ms = None;
        successor.checkpoint_ref = None;
        original.steps.push(successor);
        for has_successor in [false, true] {
            let mut job = original.clone();
            if !has_successor { job.steps.pop(); }
            assert_eq!(complete_active_step_record(&mut job, TaskProgress::new(1, Some(1), None).unwrap(), 5, true).unwrap(), "cancelled");
            assert_eq!(job.state, JobState::Cancelled);
            assert_eq!(job.steps[0].state, JobStepState::Succeeded);
            assert_eq!(job.steps[0].checkpoint_ref.as_deref(), Some("original"));
            assert_eq!(job.cancellation, original.cancellation);
            if has_successor { assert_eq!(job.steps[1].state, JobStepState::Skipped); }
            job.validate().expect("cancelled job retains the completed effect");
        }
        let mut legacy = original;
        assert_eq!(complete_active_step_record(&mut legacy, TaskProgress::new(1, Some(1), None).unwrap(), 5, false).unwrap(), "queued");
        assert!(legacy.cancellation.is_none(), "unrelated handlers retain their old contract");
    }

    #[test]
    fn supported_claim_filter_is_bounded_and_checks_only_the_next_pending_step() {
        assert!(validate_supported_operations(&[]).is_ok());
        assert!(validate_supported_operations(&["resource.scan".to_owned()]).is_ok());
        for invalid in [
            vec!["invalid operation".to_owned()],
            vec!["resource.scan".to_owned(), "resource.scan".to_owned()],
            vec!["z.last".to_owned(), "a.first".to_owned()],
            (0..257).map(|index| format!("test.operation{index:03}")).collect(),
        ] {
            assert_eq!(validate_supported_operations(&invalid).unwrap_err().kind(),
                JobQueueErrorKind::InvalidRecord);
        }
        let mut job = failed_formal_job(JobStepReplayPolicy::Checkpointed,
            Some("checkpoint-original"), Retryability::Manual);
        job.steps[0].state = JobStepState::Pending;
        job.steps[0].operation = "other.unsupported".to_owned();
        let mut second = job.steps[0].clone();
        second.step_id = "second".to_owned();
        second.operation = "resource.scan".to_owned();
        job.steps.push(second);
        let supported = ["resource.scan".to_owned()];
        assert!(!next_step_supported(&job, &supported));
        assert_eq!(next_pending_step_index(&job), Some(0));
        job.steps[0].state = JobStepState::Succeeded;
        assert!(next_step_supported(&job, &supported));
        assert_eq!(next_pending_step_index(&job), Some(1));
        job.steps[1].state = JobStepState::Succeeded;
        assert!(!next_step_supported(&job, &supported));
    }

    #[test]
    fn control_signal_registration_is_generation_safe() {
        let signals = JobControlSignals::default();
        let first = Arc::new(AtomicBool::new(false));
        let first_registration = signals.register("job", &first).expect("register first");
        assert!(signals.signal("job"));
        assert!(first.load(Ordering::Acquire));

        first.store(false, Ordering::Release);
        let replacement = Arc::new(AtomicBool::new(false));
        let replacement_registration = signals
            .register("job", &replacement)
            .expect("register replacement");
        signals.unregister("job", &first_registration);
        assert!(signals.signal("job"));
        assert!(!first.load(Ordering::Acquire));
        assert!(replacement.load(Ordering::Acquire));

        signals.unregister("job", &replacement_registration);
        assert!(!signals.signal("job"));
    }

    #[test]
    fn control_signal_without_an_active_execution_is_not_replayed() {
        let signals = JobControlSignals::default();
        assert!(!signals.signal("job"));

        let active = Arc::new(AtomicBool::new(false));
        let registration = signals.register("job", &active).expect("register active");
        assert!(!active.load(Ordering::Acquire));
        signals.unregister("job", &registration);
    }

    fn failed_formal_job(
        replay_policy: JobStepReplayPolicy,
        checkpoint_ref: Option<&str>,
        retryability: Retryability,
    ) -> JobRecord {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let error = ErrorEnvelope::new(
            "xingshi.formal.retryable_failure",
            ErrorCategory::TemporarilyUnavailable,
            "error.xingshi.formal.retryable_failure",
            retryability,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("error");
        JobRecord {
            trace,
            job_id: "xjob-test".to_owned(),
            job_type: "xingshi.formal.weekly_journal".to_owned(),
            workspace_id: "workspace-test".to_owned(),
            created_by: "person-test".to_owned(),
            state: JobState::Failed,
            steps: vec![JobStep {
                step_id: "02-source-manifest".to_owned(),
                operation: "xingshi.formal.source_manifest".to_owned(),
                state: JobStepState::Failed,
                replay_policy,
                checkpoint_ref: checkpoint_ref.map(str::to_owned),
                attempt: 3,
                max_attempts: 3,
                progress: TaskProgress::new(0, Some(1), None).expect("progress"),
                error: Some(error.clone()),
                started_at_unix_ms: Some(2),
                finished_at_unix_ms: Some(3),
            }],
            current_step_id: None,
            progress: TaskProgress::new(0, Some(1), None).expect("progress"),
            cancellation: None,
            error: Some(error),
            created_at_unix_ms: 1,
            updated_at_unix_ms: 3,
            revision: 4,
        }
    }

    #[test]
    fn ordinary_checkpoint_names_are_not_non_replayable_dispatch_markers() {
        let job = failed_formal_job(
            JobStepReplayPolicy::Checkpointed, Some(EFFECT_DISPATCH_MARKER), Retryability::Automatic,
        );
        assert!(!has_effect_dispatch_marker(&job.steps[0]));
    }

    #[test]
    fn effect_checkpoint_requires_a_canonical_binding_revision_and_policy() {
        let mut job = failed_formal_job(JobStepReplayPolicy::Checkpointed, Some("ordinary-ref"),
            Retryability::Automatic);
        let step = &mut job.steps[0];
        let binding = "ac".repeat(32);
        let checkpoint = format!("{EFFECT_CHECKPOINT_MARKER}.{binding}");
        step.checkpoint_ref = Some(checkpoint.clone());
        assert_eq!(effect_checkpoint_binding(step), Some(binding.as_str()));
        assert_eq!(effect_checkpoint_revision(step), None);
        step.checkpoint_ref = Some(format!("{checkpoint}.{}", u64::MAX));
        assert!(step.validate(&job.trace.trace_id).is_ok(), "largest revision fits the identifier");
        assert_eq!(effect_checkpoint_binding(step), Some(binding.as_str()));
        assert_eq!(effect_checkpoint_revision(step), Some(u64::MAX));

        for malformed in [
            format!("{checkpoint}.0"), format!("{checkpoint}.01"), format!("{checkpoint}.+1"),
            format!("{checkpoint}.18446744073709551616"), format!("{checkpoint}.1.2"),
            format!("{checkpoint}."), format!("{EFFECT_CHECKPOINT_MARKER}.{}", binding.to_uppercase()),
            format!("{EFFECT_CHECKPOINT_MARKER}.{}", &binding[..63]),
            EFFECT_CHECKPOINT_MARKER.to_owned(),
        ] {
            assert!(is_reserved_effect_reference(&malformed));
            step.checkpoint_ref = Some(malformed);
            assert_eq!(effect_checkpoint_binding(step), None);
            assert_eq!(effect_checkpoint_revision(step), None);
        }
        step.replay_policy = JobStepReplayPolicy::Idempotent;
        step.checkpoint_ref = Some(checkpoint);
        assert_eq!(effect_checkpoint_binding(step), None);
        assert!(replayable_effect_origin(step).is_none());

        step.replay_policy = JobStepReplayPolicy::NonReplayable;
        step.checkpoint_ref = Some(format!("{EFFECT_DISPATCH_MARKER}.{binding}.{}", u64::MAX));
        assert!(step.validate(&job.trace.trace_id).is_ok());
        assert!(has_effect_dispatch_marker(step));
        assert_eq!(effect_checkpoint_binding(step), None, "a pending effect is not a replay checkpoint");
        assert_eq!(effect_checkpoint_revision(step), None);
    }

    #[test]
    fn migration_and_limits_are_bounded() {
        let migration = job_migration_set().expect("migration");
        assert_eq!(migration.module().as_str(), "yichen.jobs");
        assert!(
            JobQueueLimits {
                max_concurrent: 2,
                lease_duration_ms: 30_000,
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn nonblocking_storage_lock_reports_busy_as_unavailable() {
        let storage = Mutex::new(());
        let _held = storage.lock().expect("storage lock");

        assert_eq!(
            try_lock_storage(&storage)
                .expect_err("busy storage must fail immediately")
                .kind(),
            JobQueueErrorKind::StorageUnavailable
        );
    }

    #[test]
    fn stopped_worker_cancellation_is_terminal_and_preserves_finished_evidence() {
        let mut job =
            failed_formal_job(JobStepReplayPolicy::Idempotent, None, Retryability::Manual);
        job.state = JobState::Running;
        job.current_step_id = Some(job.steps[0].step_id.clone());
        job.error = None;
        job.steps[0].state = JobStepState::Running;
        job.steps[0].error = None;
        job.steps[0].finished_at_unix_ms = None;
        job.steps.push(JobStep {
            step_id: "03-weekly-journal".to_owned(),
            operation: "xingshi.formal.weekly_journal_write".to_owned(),
            state: JobStepState::Pending,
            replay_policy: JobStepReplayPolicy::Idempotent,
            checkpoint_ref: None,
            attempt: 0,
            max_attempts: 3,
            progress: TaskProgress::new(0, Some(1), None).expect("progress"),
            error: None,
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
        });
        job.validate().expect("running fixture");
        let old_revision = job.revision;
        let cancellation = JobCancellation {
            requested_by: "person-test".to_owned(),
            requested_at_unix_ms: 10,
            reason_key: Some("xingshi.formal.cancel.offline_repair".to_owned()),
        };

        assert_eq!(
            cancel_job_record_after_worker_stop(&mut job, cancellation.clone(), 10)
                .expect("cancel stopped job"),
            StoppedJobCancellationDisposition::Cancelled
        );
        assert_eq!(job.state, JobState::Cancelled);
        assert_eq!(job.revision, old_revision + 1);
        assert_eq!(job.cancellation, Some(cancellation));
        assert!(job.current_step_id.is_none());
        assert_eq!(job.steps[0].state, JobStepState::Cancelled);
        assert_eq!(job.steps[1].state, JobStepState::Skipped);
        job.validate().expect("cancelled record remains valid");

        let terminal = job.clone();
        assert_eq!(
            cancel_job_record_after_worker_stop(
                &mut job,
                JobCancellation {
                    requested_by: "person-test".to_owned(),
                    requested_at_unix_ms: 11,
                    reason_key: Some("xingshi.formal.cancel.offline_repair".to_owned()),
                },
                11,
            )
            .expect("terminal is preserved"),
            StoppedJobCancellationDisposition::PreservedTerminal
        );
        assert_eq!(job, terminal);

        let mut failed =
            failed_formal_job(JobStepReplayPolicy::Idempotent, None, Retryability::Manual);
        let failed_evidence = failed.clone();
        assert_eq!(
            cancel_job_record_after_worker_stop(
                &mut failed,
                JobCancellation {
                    requested_by: "person-test".to_owned(),
                    requested_at_unix_ms: 12,
                    reason_key: Some("xingshi.formal.cancel.offline_repair".to_owned()),
                },
                12,
            )
            .expect("failed evidence is preserved"),
            StoppedJobCancellationDisposition::PreservedTerminal
        );
        assert_eq!(failed, failed_evidence);

        let mut succeeded = failed_evidence;
        succeeded.state = JobState::Succeeded;
        succeeded.error = None;
        succeeded.steps[0].state = JobStepState::Succeeded;
        succeeded.steps[0].error = None;
        succeeded.validate().expect("succeeded fixture");
        let succeeded_evidence = succeeded.clone();
        assert_eq!(
            cancel_job_record_after_worker_stop(
                &mut succeeded,
                JobCancellation {
                    requested_by: "person-test".to_owned(),
                    requested_at_unix_ms: 13,
                    reason_key: Some("xingshi.formal.cancel.offline_repair".to_owned()),
                },
                13,
            )
            .expect("completed evidence is preserved"),
            StoppedJobCancellationDisposition::PreservedTerminal
        );
        assert_eq!(succeeded, succeeded_evidence);
    }

    #[test]
    fn explicit_formal_retry_preserves_attempt_history_and_extends_one_attempt() {
        let mut job = failed_formal_job(
            JobStepReplayPolicy::Checkpointed,
            Some("xcheckpoint:xjob-test:02-source-manifest"),
            Retryability::Automatic,
        );

        prepare_failed_xingshi_formal_replay(&mut job, 4).expect("formal replay");

        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.revision, 5);
        assert!(job.error.is_none());
        assert_eq!(job.steps[0].state, JobStepState::Pending);
        assert_eq!(job.steps[0].attempt, 3);
        assert_eq!(job.steps[0].max_attempts, 4);
        assert_eq!(
            job.steps[0].checkpoint_ref.as_deref(),
            Some("xcheckpoint:xjob-test:02-source-manifest")
        );
    }

    #[test]
    fn explicit_formal_retry_refuses_missing_checkpoint_and_cancellation() {
        let mut missing_checkpoint = failed_formal_job(
            JobStepReplayPolicy::Checkpointed,
            None,
            Retryability::Automatic,
        );
        assert_eq!(
            prepare_failed_xingshi_formal_replay(&mut missing_checkpoint, 4)
                .expect_err("checkpoint required")
                .kind(),
            JobQueueErrorKind::InvalidTransition
        );

        let mut cancelled = failed_formal_job(
            JobStepReplayPolicy::Idempotent,
            None,
            Retryability::Automatic,
        );
        cancelled.state = JobState::Cancelled;
        assert_eq!(
            prepare_failed_xingshi_formal_replay(&mut cancelled, 4)
                .expect_err("cancelled work preserves user intent")
                .kind(),
            JobQueueErrorKind::InvalidTransition
        );
    }

    #[test]
    fn explicit_formal_retry_accepts_one_manual_replayable_failure() {
        let mut job =
            failed_formal_job(JobStepReplayPolicy::Idempotent, None, Retryability::Manual);
        job.steps.insert(
            0,
            JobStep {
                step_id: "01-completed".to_owned(),
                operation: "xingshi.formal.preflight".to_owned(),
                state: JobStepState::Succeeded,
                replay_policy: JobStepReplayPolicy::Idempotent,
                checkpoint_ref: Some("xcheckpoint:xjob-test:01-completed".to_owned()),
                attempt: 1,
                max_attempts: 3,
                progress: TaskProgress::new(1, Some(1), None).expect("progress"),
                error: None,
                started_at_unix_ms: Some(1),
                finished_at_unix_ms: Some(2),
            },
        );

        prepare_failed_xingshi_formal_replay(&mut job, 5)
            .expect("explicit retry should requeue the failed step");

        assert_eq!(job.steps[0].state, JobStepState::Succeeded);
        assert_eq!(job.steps[0].attempt, 1);
        assert_eq!(job.steps[1].state, JobStepState::Pending);
        assert_eq!(job.state, JobState::Queued);
        assert!(job.error.is_none());
    }

    #[test]
    fn explicit_formal_retry_refuses_the_bounded_attempt_limit() {
        let mut job = failed_formal_job(
            JobStepReplayPolicy::Idempotent,
            None,
            Retryability::Automatic,
        );
        job.steps[0].attempt = 100;
        job.steps[0].max_attempts = 100;

        assert_eq!(
            prepare_failed_xingshi_formal_replay(&mut job, 6)
                .expect_err("the explicit retry cap must remain bounded")
                .kind(),
            JobQueueErrorKind::InvalidTransition
        );
        assert_eq!(job.state, JobState::Failed);
        assert_eq!(job.steps[0].attempt, 100);
        assert_eq!(job.steps[0].max_attempts, 100);
    }
}
