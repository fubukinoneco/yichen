use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobCancellation, JobQueueLimits, JobRecord,
    JobState, JobStep, JobStepReplayPolicy, JobStepState, Retryability, TaskProgress, TraceContext,
};
use yichen_jobs::{
    JobCleanupReason, JobExecutionContext, JobExecutor, JobHandlerRegistry, JobObservationError,
    JobQueueErrorKind, JobStepHandler, JobStepOutcome, PostgresJobQueue, job_migration_set,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

struct TempRootGuard(PathBuf);

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn supported_claim_keeps_unknown_jobs_unclaimed_and_routes_the_original_next_step() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME")
        .expect("runtime environment variable")).canonicalize().expect("runtime");
    let root = std::env::temp_dir().join(format!("yichen-jobs-supported-{}-{}",
        std::process::id(), TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let _root_guard = TempRootGuard(root.clone());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog.apply_migrations(&target, &job_migration_set().expect("migration"))
        .expect("apply migration");
    let queue = Arc::new(PostgresJobQueue::new_with_heartbeat(
        catalog.connect(&target).expect("queue connect"),
        catalog.connect(&target).expect("heartbeat connect")));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as u64;
    let unknown = queue.enqueue(job("unknown-head", "unknown.uninstalled",
        JobStepReplayPolicy::Idempotent), now - 4).expect("unknown enqueue");
    let mut blocked = job("blocked-next-step", "unknown.blocked", JobStepReplayPolicy::Idempotent);
    let mut later = blocked.steps[0].clone();
    later.step_id = "step-02".to_owned();
    later.operation = "resource.scan".to_owned();
    blocked.steps.push(later);
    let blocked = queue.enqueue(blocked, now - 3).expect("blocked enqueue");
    queue.enqueue(job("resource-supported", "resource.scan", JobStepReplayPolicy::Checkpointed),
        now - 2).expect("resource enqueue");
    queue.enqueue(job("xingshi-supported", "xingshi.maintenance", JobStepReplayPolicy::Idempotent),
        now - 1).expect("xingshi enqueue");
    let limits = JobQueueLimits { max_concurrent: 2, lease_duration_ms: 10_000 };
    assert!(queue.claim_supported("empty-worker", now, &limits, &[]).expect("empty filter").is_none());
    let resource_handlers = Arc::new(JobHandlerRegistry::default());
    resource_handlers.register("resource.scan", Arc::new(SuccessHandler)).expect("resource handler");
    let resource_executor = JobExecutor::new(Arc::clone(&queue), resource_handlers, limits.clone())
        .expect("resource executor");
    let xingshi_handlers = Arc::new(JobHandlerRegistry::default());
    xingshi_handlers.register("xingshi.maintenance", Arc::new(SuccessHandler)).expect("xingshi handler");
    let xingshi_executor = JobExecutor::new(Arc::clone(&queue), xingshi_handlers, limits.clone())
        .expect("xingshi executor");
    assert!(resource_executor.run_once("resource-worker").expect("resource run"));
    assert!(!resource_executor.run_once("resource-worker").expect("no resource work"));
    assert!(xingshi_executor.run_once("xingshi-worker").expect("xingshi run"));
    assert!(!xingshi_executor.run_once("xingshi-worker").expect("no xingshi work"));
    assert_eq!(queue.get("unknown-head").expect("unknown get"), Some(unknown.clone()));
    assert_eq!(queue.get("blocked-next-step").expect("blocked get"), Some(blocked));
    let completed = queue.get("resource-supported").expect("resource get").expect("resource");
    assert_eq!(completed.state, JobState::Succeeded);
    assert_eq!(completed.steps[0].attempt, 1);
    assert_eq!(completed.steps[0].checkpoint_ref.as_deref(), Some("initial-checkpoint"));

    let first = queue.claim_supported("blocked-worker", now, &limits,
        &["unknown.blocked".to_owned()]).expect("original first step claim").expect("first lease");
    assert_eq!(first.job.job_id, "blocked-next-step");
    assert_eq!(first.job.current_step_id.as_deref(), Some("step-01"));
    assert_eq!(first.job.steps[1].attempt, 0);
    queue.complete_step("blocked-next-step", "blocked-worker", now,
        TaskProgress::new(1, Some(2), None).expect("progress")).expect("complete first");
    let next = queue.claim_supported("resource-worker", now, &limits,
        &["resource.scan".to_owned()]).expect("second step claim").expect("second lease");
    assert_eq!(next.job.current_step_id.as_deref(), Some("step-02"));
    assert_eq!(next.job.steps[0].attempt, 1);
    assert_eq!(next.job.steps[1].attempt, 1);
    let paused = queue.request_pause("blocked-next-step", next.job.revision, now).expect("request pause");
    assert_eq!(queue.resume("blocked-next-step", next.job.revision, now).unwrap_err().kind(),
        JobQueueErrorKind::RevisionConflict);
    let checkpoint = queue.safe_point("blocked-next-step", "resource-worker", now, 10_000,
        paused.progress, Some("original-step-checkpoint".to_owned())).expect("pause at safe point");
    assert_eq!(checkpoint.state, JobState::Paused);
    queue.resume("blocked-next-step", checkpoint.revision, now).expect("resume");
    let resumed = queue.claim_supported("resource-worker", now, &limits,
        &["resource.scan".to_owned()]).expect("resume claim").expect("resume lease");
    assert_eq!(resumed.job.steps[1].attempt, 1);
    assert_eq!(resumed.job.steps[1].checkpoint_ref.as_deref(), Some("original-step-checkpoint"));
    queue.complete_step("blocked-next-step", "resource-worker", now,
        TaskProgress::new(2, Some(2), None).expect("complete progress")).expect("complete second");
    assert_eq!(queue.get("unknown-head").expect("unknown final get"), Some(unknown));
    drop(resource_executor);
    drop(xingshi_executor);
    drop(queue);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("stop owned postgres");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn queue_claim_limit_lease_and_restart_recovery_use_real_postgres() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-jobs-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let _root_guard = TempRootGuard(root.clone());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &job_migration_set().expect("migration"))
        .expect("apply migration");
    let mut business_client = catalog.connect(&target).expect("connect");
    let business_pid: i32 = business_client
        .query_one("SELECT pg_backend_pid()", &[])
        .expect("business backend")
        .get(0);
    let queue = Arc::new(PostgresJobQueue::new_with_observation(
        business_client,
        catalog.connect(&target).expect("heartbeat connect"),
        Some(catalog.connect(&target).expect("observation connect")),
    ));
    assert!(
        queue
            .observe_list(200)
            .expect("read-only observation")
            .is_empty()
    );
    assert_eq!(
        queue.observe_list(0),
        Err(JobObservationError::InvalidRequest)
    );
    let mut locker = catalog.connect(&target).expect("lock fixture connect");
    let mut lock = locker.transaction().expect("lock transaction");
    lock.batch_execute("LOCK TABLE yichen_jobs.queue IN ACCESS EXCLUSIVE MODE")
        .expect("exclusive fixture lock");
    let started = std::time::Instant::now();
    assert_eq!(queue.observe_list(200), Err(JobObservationError::TimedOut));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "observation must not wait behind DDL"
    );
    lock.rollback().expect("release fixture lock");
    assert!(
        queue
            .observe_list(200)
            .expect("observer recovers after timeout")
            .is_empty()
    );
    queue
        .enqueue(
            job("job-a", "resource.scan", JobStepReplayPolicy::Idempotent),
            1_100,
        )
        .expect("enqueue a");
    queue
        .enqueue(
            job("job-b", "resource.scan", JobStepReplayPolicy::NonReplayable),
            1_101,
        )
        .expect("enqueue b");
    let queued_revision = queue
        .observe_list(200)
        .expect("observe queued jobs")
        .into_iter()
        .find(|job| job.job_id == "job-a")
        .expect("job a")
        .revision;
    let mut row_lock = locker.transaction().expect("row lock transaction");
    row_lock
        .query_one(
            "SELECT job_id FROM yichen_jobs.queue WHERE job_id = 'job-a' FOR UPDATE",
            &[],
        )
        .expect("lock a for business contention fixture");
    let contended_queue = Arc::clone(&queue);
    let business =
        thread::spawn(move || contended_queue.request_pause("job-a", queued_revision, 1_110));
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut diagnostic = catalog
        .connect(&target)
        .expect("fixture diagnostic connect");
    loop {
        let waiting: Option<bool> = diagnostic
            .query_one(
                "SELECT wait_event_type = 'Lock' FROM pg_stat_activity WHERE pid = $1",
                &[&business_pid],
            )
            .expect("observe business lock wait")
            .get(0);
        if waiting == Some(true) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "business client must reach the row lock"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let started = std::time::Instant::now();
    assert_eq!(
        queue
            .observe_list(200)
            .expect("observer uses its own client")
            .len(),
        2
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "observation cannot wait for the mutation client"
    );
    row_lock
        .rollback()
        .expect("release business fixture row lock");
    assert_eq!(
        business
            .join()
            .expect("business worker")
            .expect_err("queued jobs cannot pause")
            .kind(),
        JobQueueErrorKind::InvalidTransition
    );
    let two = JobQueueLimits {
        max_concurrent: 2,
        lease_duration_ms: 10_000,
    };
    let first = queue
        .claim("worker-01", 1_200, &two)
        .expect("claim a")
        .expect("lease a");
    assert_eq!(first.job.job_id, "job-a");
    assert_eq!(first.job.steps[0].attempt, 1);
    queue
        .renew_lease(
            &first.job.job_id,
            "worker-01",
            first.job.revision,
            1_250,
            10_000,
        )
        .expect("renew");
    let second = queue
        .claim("worker-02", 1_201, &two)
        .expect("claim b")
        .expect("lease b");
    assert_eq!(second.job.job_id, "job-b");

    let recovered = queue.recover_startup(1_300).expect("recover startup");
    assert_eq!(recovered.inspected, 2);
    assert_eq!(recovered.requeued, 1);
    assert_eq!(recovered.failed, 1);
    let one = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 10_000,
    };
    let resumed = queue
        .claim("worker-03", 1_400, &one)
        .expect("resume")
        .expect("resumed lease");
    assert_eq!(resumed.job.job_id, "job-a");
    assert_eq!(resumed.job.steps[0].attempt, 2);
    assert!(
        queue
            .claim("worker-04", 1_401, &one)
            .expect("limited claim")
            .is_none()
    );

    let pause_requested = queue
        .request_pause("job-a", resumed.job.revision, 1_410)
        .expect("request pause");
    let paused = queue
        .safe_point(
            "job-a",
            "worker-03",
            1_411,
            10_000,
            TaskProgress::new(1, Some(2), None).expect("progress"),
            None,
        )
        .expect("acknowledge pause");
    assert_eq!(pause_requested.state, JobState::PauseRequested);
    assert_eq!(paused.state, JobState::Paused);
    let resumed_record = queue
        .resume("job-a", paused.revision, 1_420)
        .expect("resume paused");
    let resumed_lease = queue
        .claim("worker-05", 1_421, &one)
        .expect("reclaim")
        .expect("resumed lease");
    assert_eq!(resumed_lease.job.steps[0].attempt, 2);
    queue
        .request_cancel(
            "job-a",
            resumed_lease.job.revision,
            JobCancellation {
                requested_by: "person-01".to_owned(),
                requested_at_unix_ms: 1_422,
                reason_key: Some("job.cancel.user".to_owned()),
            },
            1_422,
        )
        .expect("request cancel");
    let cancelled = queue
        .safe_point(
            "job-a",
            "worker-05",
            1_423,
            10_000,
            resumed_record.progress,
            None,
        )
        .expect("acknowledge cancel");
    assert_eq!(cancelled.state, JobState::Cancelled);

    queue
        .enqueue(
            job("job-c", "resource.scan", JobStepReplayPolicy::Idempotent),
            1_500,
        )
        .expect("enqueue success job");
    queue
        .enqueue(
            job("job-d", "resource.fail", JobStepReplayPolicy::Idempotent),
            1_501,
        )
        .expect("enqueue failure job");
    let cleaned = Arc::new(AtomicBool::new(false));
    let registry = Arc::new(JobHandlerRegistry::default());
    registry
        .register("resource.scan", Arc::new(SuccessHandler))
        .expect("register success");
    registry
        .register(
            "resource.fail",
            Arc::new(FailureHandler {
                cleaned: Arc::clone(&cleaned),
            }),
        )
        .expect("register failure");
    let executor = JobExecutor::new(Arc::clone(&queue), registry, one).expect("executor");
    assert!(executor.run_once("executor-01").expect("run success"));
    assert!(executor.run_once("executor-01").expect("run failure"));
    assert_eq!(
        queue.get("job-c").expect("get c").expect("job c").state,
        JobState::Succeeded
    );
    assert_eq!(
        queue.get("job-d").expect("get d").expect("job d").state,
        JobState::Failed
    );
    assert!(cleaned.load(Ordering::SeqCst));

    queue
        .enqueue(
            job(
                "job-e",
                "transfer.local_copy",
                JobStepReplayPolicy::Idempotent,
            ),
            1_600,
        )
        .expect("enqueue commit race job");
    let committed = queue
        .claim(
            "executor-02",
            1_601,
            &JobQueueLimits {
                max_concurrent: 1,
                lease_duration_ms: 10_000,
            },
        )
        .expect("claim commit race")
        .expect("commit race lease");
    queue
        .request_cancel(
            "job-e",
            committed.job.revision,
            JobCancellation {
                requested_by: "person-01".to_owned(),
                requested_at_unix_ms: 1_602,
                reason_key: Some("job.cancel.user".to_owned()),
            },
            1_602,
        )
        .expect("late cancel request");
    let completed = queue
        .complete_step(
            "job-e",
            "executor-02",
            1_603,
            TaskProgress::new(1, Some(1), None).expect("completed progress"),
        )
        .expect("completed work wins after irreversible commit");
    assert_eq!(completed.state, JobState::Succeeded);
    assert!(completed.cancellation.is_none());

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    queue
        .enqueue(
            job(
                "job-f",
                "resource.lease_fence",
                JobStepReplayPolicy::Checkpointed,
            ),
            now,
        )
        .expect("enqueue lease loss job");
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let cancellation_observed = Arc::new(AtomicBool::new(false));
    let checkpoint_rejected = Arc::new(AtomicBool::new(false));
    let commit_rejected = Arc::new(AtomicBool::new(false));
    let host_checkpoint_written = Arc::new(AtomicBool::new(false));
    let business_commit_written = Arc::new(AtomicBool::new(false));
    let lease_registry = Arc::new(JobHandlerRegistry::default());
    lease_registry
        .register(
            "resource.lease_fence",
            Arc::new(LeaseLossHandler {
                entered: Arc::clone(&entered),
                cancellation_observed: Arc::clone(&cancellation_observed),
                checkpoint_rejected: Arc::clone(&checkpoint_rejected),
                commit_rejected: Arc::clone(&commit_rejected),
                host_checkpoint_written: Arc::clone(&host_checkpoint_written),
                business_commit_written: Arc::clone(&business_commit_written),
            }),
        )
        .expect("register lease loss handler");
    let lease_limits = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 1_000,
    };
    let lease_executor = Arc::new(
        JobExecutor::new(Arc::clone(&queue), lease_registry, lease_limits.clone())
            .expect("lease executor"),
    );
    let old_worker = {
        let lease_executor = Arc::clone(&lease_executor);
        thread::spawn(move || lease_executor.run_once("lease-old-worker"))
    };
    {
        let (lock, wake) = &*entered;
        let entered = lock.lock().expect("entered lock");
        let (entered, _) = wake
            .wait_timeout_while(entered, Duration::from_secs(5), |entered| !*entered)
            .expect("entered wait");
        if !*entered {
            if old_worker.is_finished() {
                let result = old_worker.join().expect("old worker join");
                panic!("old worker exited before entering the handler: {result:?}");
            } else {
                panic!("old worker did not enter the handler");
            }
        }
    }
    let takeover_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let mut takeover_admin = catalog.connect(&target).expect("takeover admin");
    takeover_admin
        .execute(
            "UPDATE yichen_jobs.queue
             SET lease_expires_at_unix_ms = $1
             WHERE job_id = 'job-f' AND lease_owner = 'lease-old-worker'",
            &[&i64::try_from(takeover_now.saturating_sub(1)).expect("timestamp")],
        )
        .expect("expire old lease");
    let takeover = queue
        .claim("lease-new-worker", takeover_now, &lease_limits)
        .expect("takeover claim")
        .expect("takeover lease");
    assert_eq!(takeover.job.job_id, "job-f");
    assert_eq!(takeover.job.steps[0].attempt, 2);
    let old_result = old_worker.join().expect("old worker join");
    assert!(
        old_result.is_err(),
        "lease heartbeat rejection must terminate the old execution"
    );
    assert!(cancellation_observed.load(Ordering::Acquire));
    assert!(checkpoint_rejected.load(Ordering::Acquire));
    assert!(commit_rejected.load(Ordering::Acquire));
    assert!(!host_checkpoint_written.load(Ordering::Acquire));
    assert!(!business_commit_written.load(Ordering::Acquire));
    let takeover_owner: String = takeover_admin
        .query_one(
            "SELECT lease_owner FROM yichen_jobs.queue WHERE job_id = 'job-f'",
            &[],
        )
        .expect("takeover owner")
        .get(0);
    assert_eq!(takeover_owner, "lease-new-worker");

    queue
        .complete_step(
            "job-f",
            "lease-new-worker",
            takeover_now.saturating_add(1),
            TaskProgress::new(1, Some(1), None).expect("takeover completion"),
        )
        .expect("complete takeover execution");

    let fence_now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let mut exact_fence_job = job(
        "job-g",
        "resource.same_operation",
        JobStepReplayPolicy::Idempotent,
    );
    let mut second_step = exact_fence_job.steps[0].clone();
    second_step.step_id = "step-02".to_owned();
    second_step.checkpoint_ref = None;
    exact_fence_job.steps.push(second_step);
    queue
        .enqueue(exact_fence_job, fence_now)
        .expect("enqueue exact step fence job");
    let short_lease = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 1_000,
    };
    queue
        .claim("exact-fence-worker", fence_now, &short_lease)
        .expect("claim exact step fence job")
        .expect("exact step fence lease");
    queue
        .assert_owned_step_lease(
            "job-g",
            "exact-fence-worker",
            "step-01",
            1,
            fence_now.saturating_add(1),
        )
        .expect("current exact step is accepted");
    assert_eq!(
        queue
            .assert_owned_step_lease(
                "job-g",
                "exact-fence-worker",
                "step-02",
                1,
                fence_now.saturating_add(1),
            )
            .expect_err("a later step with the same operation must be rejected")
            .kind(),
        JobQueueErrorKind::LeaseRejected
    );

    let mut lock_client = catalog.connect(&target).expect("lease wait lock client");
    let mut lock_transaction = lock_client.transaction().expect("lease wait transaction");
    lock_transaction
        .query_one(
            "SELECT job_id FROM yichen_jobs.queue WHERE job_id = 'job-g' FOR UPDATE",
            &[],
        )
        .expect("lock exact fence row");
    let (fence_started_tx, fence_started_rx) = std::sync::mpsc::channel();
    let external_write_ran = Arc::new(AtomicBool::new(false));
    let fence_thread = {
        let queue = Arc::clone(&queue);
        let external_write_ran = Arc::clone(&external_write_ran);
        thread::spawn(move || {
            let started = std::time::Instant::now();
            fence_started_tx.send(()).expect("signal fence start");
            let result = queue.with_owned_lease_fence(
                "job-g",
                "exact-fence-worker",
                "step-01",
                1,
                fence_now.saturating_add(1),
                || external_write_ran.store(true, Ordering::Release),
            );
            (started.elapsed(), result)
        })
    };
    fence_started_rx.recv().expect("wait for fence start");
    thread::sleep(Duration::from_millis(1_300));
    lock_transaction.commit().expect("release exact fence row");
    let (waited, fence_result) = fence_thread.join().expect("join exact fence thread");
    assert!(waited >= Duration::from_millis(1_250));
    assert_eq!(
        fence_result
            .expect_err("a lease expiring while FOR SHARE waits must be rejected")
            .kind(),
        JobQueueErrorKind::LeaseRejected
    );
    assert!(!external_write_ran.load(Ordering::Acquire));

    drop(queue);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

struct LeaseLossHandler {
    entered: Arc<(Mutex<bool>, Condvar)>,
    cancellation_observed: Arc<AtomicBool>,
    checkpoint_rejected: Arc<AtomicBool>,
    commit_rejected: Arc<AtomicBool>,
    host_checkpoint_written: Arc<AtomicBool>,
    business_commit_written: Arc<AtomicBool>,
}

impl JobStepHandler for LeaseLossHandler {
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        {
            let (lock, wake) = &*self.entered;
            *lock.lock().expect("entered lock") = true;
            wake.notify_all();
        }
        let cancellation = context.cancellation_token();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !cancellation.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        self.cancellation_observed
            .store(cancellation.load(Ordering::Acquire), Ordering::Release);
        let checkpoint = context.safe_point(
            TaskProgress::new(0, Some(1), Some("job.old_worker_checkpoint".to_owned()))
                .expect("checkpoint progress"),
            Some("old-worker-checkpoint".to_owned()),
        );
        self.checkpoint_rejected.store(
            checkpoint
                .as_ref()
                .is_err_and(|error| error.kind() == JobQueueErrorKind::LeaseRejected),
            Ordering::Release,
        );
        if checkpoint.is_ok() {
            self.host_checkpoint_written.store(true, Ordering::Release);
        }
        let fence = context.lease_fence();
        self.commit_rejected.store(
            fence
                .as_ref()
                .is_err_and(|error| error.kind() == JobQueueErrorKind::LeaseRejected),
            Ordering::Release,
        );
        if fence.is_ok() {
            self.business_commit_written.store(true, Ordering::Release);
        }
        JobStepOutcome::Succeeded(TaskProgress::new(1, Some(1), None).expect("progress"))
    }
}

fn job(job_id: &str, operation: &str, replay_policy: JobStepReplayPolicy) -> JobRecord {
    let checkpoint_ref = (replay_policy == JobStepReplayPolicy::Checkpointed)
        .then(|| "initial-checkpoint".to_owned());
    JobRecord {
        trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace"),
        job_id: job_id.to_owned(),
        job_type: "resource.scan".to_owned(),
        workspace_id: "workspace-01".to_owned(),
        created_by: "person-01".to_owned(),
        state: JobState::Created,
        steps: vec![JobStep {
            step_id: "step-01".to_owned(),
            operation: operation.to_owned(),
            state: JobStepState::Pending,
            replay_policy,
            checkpoint_ref,
            attempt: 0,
            max_attempts: 3,
            progress: TaskProgress::new(0, Some(1), None).expect("step progress"),
            error: None,
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
        }],
        current_step_id: None,
        progress: TaskProgress::new(0, Some(1), None).expect("job progress"),
        cancellation: None,
        error: None,
        created_at_unix_ms: 1_000,
        updated_at_unix_ms: 1_000,
        revision: 1,
    }
}

struct SuccessHandler;

impl JobStepHandler for SuccessHandler {
    fn execute(&self, _context: &mut JobExecutionContext) -> JobStepOutcome {
        JobStepOutcome::Succeeded(TaskProgress::new(1, Some(1), None).expect("progress"))
    }
}

struct FailureHandler {
    cleaned: Arc<AtomicBool>,
}

impl JobStepHandler for FailureHandler {
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        JobStepOutcome::Failed {
            error: ErrorEnvelope::new(
                "job.test_failure",
                ErrorCategory::Internal,
                "error.job.test_failure",
                Retryability::Never,
                ErrorSeverity::Error,
                context.job().trace.trace_id.clone(),
            )
            .expect("error"),
            retry_after_ms: None,
        }
    }

    fn cleanup(
        &self,
        _job: &JobRecord,
        _step: &JobStep,
        reason: JobCleanupReason,
    ) -> Result<(), Box<ErrorEnvelope>> {
        assert_eq!(reason, JobCleanupReason::Failed);
        self.cleaned.store(true, Ordering::SeqCst);
        Ok(())
    }
}
