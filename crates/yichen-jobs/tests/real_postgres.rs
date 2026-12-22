use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobCancellation, JobQueueLimits, JobRecord,
    JobState, JobStep, JobStepReplayPolicy, JobStepState, Retryability, TaskProgress, TraceContext,
};
use yichen_jobs::{
    JobCleanupReason, JobControl, JobExecutionContext, JobExecutor, JobExecutorErrorKind,
    JobHandlerRegistry, JobObservationError, JobQueueErrorKind, JobStepHandler, JobStepOutcome,
    PostgresJobQueue, effect_checkpoint_binding, effect_checkpoint_revision,
    has_pending_effect_dispatch, job_migration_set,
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
    later.replay_policy = JobStepReplayPolicy::Checkpointed;
    later.checkpoint_ref = Some("initial-checkpoint".to_owned());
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

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn queue_recovery_preserves_unacknowledged_control_intents() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-jobs-control-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("fixture root");
    let root = root.canonicalize().expect("canonical fixture root");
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
    let mut catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &job_migration_set().expect("migration"))
        .expect("apply migration");
    let mut queue = PostgresJobQueue::new(catalog.connect(&target).expect("connect"));
    let limits = JobQueueLimits { max_concurrent: 6, lease_duration_ms: 1_000 };

    for (mode, now) in [("cold", 10_000), ("expiry", 20_000)] {
        use JobStepReplayPolicy::{Checkpointed, Idempotent, NonReplayable};
        let cases = [
            ("cancel-replay", Idempotent, JobState::CancelRequested),
            ("cancel-unsafe", NonReplayable, JobState::CancelRequested),
            ("pause-replay", Checkpointed, JobState::PauseRequested),
            ("pause-unsafe", NonReplayable, JobState::PauseRequested),
            ("ordinary-replay", Idempotent, JobState::Running),
            ("ordinary-unsafe", NonReplayable, JobState::Running),
        ];
        let mut requests = Vec::new();
        for (index, (kind, replay, state)) in cases.into_iter().enumerate() {
            let id = format!("{mode}-{kind}");
            let worker = format!("worker-{index}");
            queue.enqueue(job(&id, "resource.scan", replay), now).expect("enqueue");
            let lease = queue.claim(&worker, now, &limits).expect("claim").expect("lease");
            assert_eq!(lease.job.job_id, id);
            let accepted = match state {
                JobState::CancelRequested => queue.request_cancel(&id, lease.job.revision,
                    JobCancellation {
                        requested_by: "person-01".to_owned(),
                        requested_at_unix_ms: now + 10,
                        reason_key: Some("job.cancel.user".to_owned()),
                    }, now + 10).expect("accept cancel"),
                JobState::PauseRequested => queue.request_pause(&id, lease.job.revision, now + 10)
                    .expect("accept pause"),
                _ => lease.job,
            };
            assert_eq!(accepted.state, state);
            requests.push((kind, worker, accepted));
        }
        assert_eq!(queue.recover_expired(now + 999).expect("healthy leases").inspected, 0);
        let recovered = if mode == "cold" {
            drop(queue);
            drop(catalog);
            manager.stop(StopReason::ApplicationShutdown).expect("stop owned test cluster");
            manager.start().expect("restart owned test cluster");
            catalog = manager.database_catalog().expect("reopen catalog");
            queue = PostgresJobQueue::new(catalog.connect(&target).expect("reopen queue"));
            queue.recover_startup(now + 100).expect("cold recovery with control intents")
        } else {
            queue.recover_expired(now + 1_000).expect("expired recovery with control intents")
        };
        assert_eq!((recovered.inspected, recovered.requeued, recovered.failed), (6, 1, 1));

        let mut retained = Vec::new();
        for (kind, worker, original) in requests {
            let job = queue.get(&original.job_id).expect("read original key").expect("original record");
            assert_eq!(job.revision, original.revision + 1);
            assert_eq!(job.steps[0].attempt, original.steps[0].attempt);
            assert_eq!(job.steps[0].checkpoint_ref, original.steps[0].checkpoint_ref);
            assert_eq!(job.trace, original.trace);
            let expected = match kind {
                "ordinary-replay" => JobState::Queued,
                "ordinary-unsafe" => JobState::Failed,
                _ => JobState::Interrupted,
            };
            assert_eq!(job.state, expected, "{mode}: {kind}");
            if expected == JobState::Interrupted {
                assert_eq!(job.cancellation, original.cancellation);
                assert_eq!(job.current_step_id, original.current_step_id);
                assert_eq!(job.steps[0].state, JobStepState::Interrupted);
                assert_eq!(job.steps[0].started_at_unix_ms, original.steps[0].started_at_unix_ms);
                assert_eq!(job.steps[0].finished_at_unix_ms, None);
                assert_eq!(queue.heartbeat_lease(&job.job_id, &worker, now + 1_001, 1_000)
                    .expect_err("old worker loses lease").kind(), JobQueueErrorKind::LeaseRejected);
                retained.push((kind, job));
            }
        }
        assert_eq!(queue.recover_startup(now + 1_002).expect("repeat startup").inspected, 0);
        assert_eq!(queue.recover_expired(now + 1_002).expect("repeat expiry").inspected, 0);
        let ordinary = queue.claim("next-worker", now + 1_003, &limits)
            .expect("claim ordinary").expect("ordinary lease despite held rows");
        assert_eq!(ordinary.job.job_id, format!("{mode}-ordinary-replay"));
        assert_eq!(ordinary.job.steps[0].attempt, 2);
        queue.complete_step(&ordinary.job.job_id, "next-worker", now + 1_004,
            TaskProgress::new(1, Some(1), None).expect("progress")).expect("complete ordinary");
        assert!(queue.claim("next-worker", now + 1_005, &limits).expect("no automatic replay").is_none());
        for (kind, job) in retained {
            assert_eq!(queue.get(&job.job_id).expect("read hold"), Some(job.clone()));
            if kind == "pause-replay" {
                assert_eq!(queue.resume(&job.job_id, job.revision - 1, now + 1_006)
                    .expect_err("not original revision").kind(), JobQueueErrorKind::RevisionConflict);
                queue.resume(&job.job_id, job.revision, now + 1_006).expect("explicit safe resume");
                let lease = queue.claim("next-worker", now + 1_007, &limits)
                    .expect("claim resumed").expect("resumed original lease");
                assert_eq!(lease.job.job_id, job.job_id);
                assert_eq!(lease.job.steps[0].attempt, 2);
                assert_eq!(lease.job.steps[0].checkpoint_ref, job.steps[0].checkpoint_ref);
                queue.complete_step(&lease.job.job_id, "next-worker", now + 1_008,
                    TaskProgress::new(1, Some(1), None).expect("progress")).expect("complete resumed");
            } else {
                assert_eq!(queue.resume(&job.job_id, job.revision, now + 1_006)
                    .expect_err("no unsafe replay").kind(), JobQueueErrorKind::InvalidTransition);
            }
        }
    }
    drop(queue);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("stop owned test cluster");
}

#[test]
#[ignore = "requires managed scratch and the prepared PostgreSQL Windows runtime"]
fn effect_dispatch_recovery_preserves_unresolved_attempts_and_fences_old_owners() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize().expect("canonical runtime");
    let scratch = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT")
        .expect("use the managed artifact runner")).canonicalize().expect("managed scratch");
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
        .canonicalize().expect("workspace");
    let managed_runs = workspace.join(".tmp").join("managed-runs");
    let run = scratch.parent().expect("managed run");
    assert_eq!(run.parent(), Some(managed_runs.as_path()), "use workspace managed scratch");
    assert_eq!(scratch.file_name().and_then(|name| name.to_str()), Some("scratch"));
    assert!(run.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
        name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
    }), "managed run id");
    let root = scratch.join(format!("job-effect-dispatch-{}-{}",
        std::process::id(), TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&root).expect("new fixture directory inside managed scratch");
    assert_eq!(root.canonicalize().expect("fixture identity"), root);
    let _root_guard = TempRootGuard(root.clone());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).expect("fixture credential");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog.apply_migrations(&target, &job_migration_set().expect("migration")).expect("apply");
    let mut primary = catalog.connect(&target).expect("queue connection");
    let queue_pid: i32 = primary.query_one("SELECT pg_backend_pid()", &[]).expect("pid").get(0);
    let queue = Arc::new(PostgresJobQueue::new_with_heartbeat(
        primary, catalog.connect(&target).expect("heartbeat connection")));
    let limits = JobQueueLimits { max_concurrent: 1, lease_duration_ms: 30_000 };
    let enqueue = |id, policy| queue.enqueue(job(id, "resource.effect_fixture", policy),
        dispatch_test_now()).expect("enqueue fixture");

    exercise_bound_effect_checkpoints(&queue, &limits);

    for (id, control, finish) in [
        ("paused-before-begin", JobControl::Paused, None),
        ("cancelled-before-begin", JobControl::Cancelled, None),
        ("pause-after-begin", JobControl::Paused, Some(false)),
        ("cancel-after-begin", JobControl::Cancelled, Some(false)),
        ("finish-then-pause", JobControl::Paused, Some(true)),
        ("finish-then-cancel", JobControl::Cancelled, Some(true)),
    ] {
        enqueue(id, JobStepReplayPolicy::Idempotent);
        let control_queue = Arc::clone(&queue);
        let executor = dispatch_test_executor(&queue, &limits, move |context| {
            if finish.is_some() {
                context.begin_effect_dispatch().expect("begin owns a running lease");
                assert!(has_pending_effect_dispatch(context.job()));
                assert_eq!(context.begin_effect_dispatch().unwrap_err().kind(),
                    JobQueueErrorKind::InvalidTransition, "fence cannot be nested");
            }
            let now = dispatch_test_now();
            let revision = context.job().revision;
            let accepted = match control {
                JobControl::Paused => control_queue.request_pause(id, revision, now),
                JobControl::Cancelled => control_queue.request_cancel(
                    id, revision, dispatch_test_cancellation(now), now),
                JobControl::Continue => unreachable!(),
            }.expect("control must not wait for network side effects");
            if finish == Some(true) {
                context.finish_effect_dispatch().expect("save identity, then finish");
                assert_eq!(context.job().state, accepted.state);
                assert_eq!(context.job().cancellation, accepted.cancellation);
                assert!(!has_pending_effect_dispatch(context.job()));
            } else if finish.is_none() {
                assert_eq!(context.begin_effect_dispatch().unwrap_err().kind(),
                    JobQueueErrorKind::InvalidTransition, "control already requested");
            }
            let progress = context.step().progress.clone();
            let result = context.safe_point(progress, None);
            if finish == Some(false) {
                assert_eq!(result.unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
                assert_eq!(context.job().state, JobState::Interrupted);
                assert_eq!(context.job().cancellation, accepted.cancellation);
            } else {
                assert_eq!(result.expect("ordinary control after proof"), control);
            }
            JobStepOutcome::Stopped
        });
        assert!(executor.run_once("dispatch-worker").expect("control handled"));
        let stored = queue.get(id).unwrap().unwrap();
        if finish == Some(false) {
            assert_dispatch_test_hold(&queue, &stored);
            assert_eq!(stored.cancellation.is_some(), control == JobControl::Cancelled);
        } else {
            assert_eq!(stored.state, if control == JobControl::Paused {
                JobState::Paused
            } else { JobState::Cancelled });
            assert!(!has_pending_effect_dispatch(&stored));
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Exit {
        HoldLegacy,
        Failure,
        Panic,
        UnprovenCompletion,
        ProvenRetry,
        FailureDuringCancel,
    }
    for (id, outcome) in [("explicit-legacy-hold", Exit::HoldLegacy),
        ("handler-failed", Exit::Failure), ("handler-panicked", Exit::Panic),
        ("complete-without-proof", Exit::UnprovenCompletion),
        ("verified-finish-before-retry", Exit::ProvenRetry),
        ("raw-failure-during-cancel", Exit::FailureDuringCancel)] {
        enqueue(id, JobStepReplayPolicy::Idempotent);
        let guarded_queue = Arc::clone(&queue);
        let executor = dispatch_test_executor(&queue, &limits, move |context| {
            if outcome == Exit::HoldLegacy {
                context.hold_for_reconciliation().expect("freeze legacy attempt with no ticket");
                assert_eq!(context.job().state, JobState::Interrupted);
                return JobStepOutcome::Stopped;
            }
            context.begin_effect_dispatch().expect("fence external work");
            if outcome == Exit::Panic {
                panic!("synthetic panic after fencing dispatch");
            }
            if outcome == Exit::UnprovenCompletion {
                let held = guarded_queue.complete_step_preserving_cancellation(
                    id, "dispatch-worker", dispatch_test_now(), context.step().progress.clone())
                    .expect("unproven completion must hold instead");
                assert_eq!(held.state, JobState::Interrupted);
                return JobStepOutcome::Stopped;
            }
            if outcome == Exit::ProvenRetry {
                context.finish_effect_dispatch().expect("recorded identity before retry");
            }
            if outcome == Exit::FailureDuringCancel {
                let now = dispatch_test_now();
                guarded_queue.request_cancel(id, context.job().revision,
                    dispatch_test_cancellation(now), now).expect("request cancellation");
                let held = guarded_queue.fail_step(id, "dispatch-worker", now,
                    dispatch_test_failure(context.job()), Some(now))
                    .expect("failure without proof must hold");
                assert_eq!(held.state, JobState::Interrupted);
                assert!(held.cancellation.is_some());
                return JobStepOutcome::Stopped;
            }
            JobStepOutcome::Failed {
                error: dispatch_test_failure(context.job()),
                retry_after_ms: Some(0),
            }
        });
        let worked = executor.run_once("dispatch-worker");
        let stored = queue.get(id).unwrap().unwrap();
        if outcome == Exit::ProvenRetry {
            assert!(worked.expect("ordinary failure after finish"));
            assert_eq!(stored.state, JobState::Queued);
            assert_eq!(stored.steps[0].replay_policy, JobStepReplayPolicy::Idempotent);
            assert!(stored.steps[0].checkpoint_ref.is_none());
            let lease = queue.claim("retry-worker", dispatch_test_now(), &limits)
                .expect("claim retry").expect("authorized retry");
            assert_eq!(lease.job.steps[0].attempt, 2);
            queue.complete_step(id, "retry-worker", dispatch_test_now(), stored.progress)
                .expect("finish retry");
        } else {
            assert_dispatch_test_hold(&queue, &stored);
            // Raw queue calls already revoked the lease, so a later
            // stale context cannot persist its own hold a second time.
            assert_eq!(worked.is_ok(), !matches!(outcome, Exit::UnprovenCompletion | Exit::FailureDuringCancel));
            assert_eq!(stored.cancellation.is_some(), outcome == Exit::FailureDuringCancel);
        }
    }

    for (id, cold) in [("cold-dispatch-recovery", true), ("expired-dispatch-recovery", false)] {
        enqueue(id, JobStepReplayPolicy::Idempotent);
        let recovery = Arc::clone(&queue);
        let executor = dispatch_test_executor(&queue, &limits, move |context| {
            context.begin_effect_dispatch().expect("fence before lost response");
            let now = dispatch_test_now() + 31_000;
            let summary = if cold { recovery.recover_startup(now) } else { recovery.recover_expired(now) }
                .expect("recover abandoned dispatch");
            assert_eq!((summary.inspected, summary.requeued, summary.failed), (1, 0, 0));
            assert_eq!(context.finish_effect_dispatch().unwrap_err().kind(),
                JobQueueErrorKind::LeaseRejected, "former owner may not clear hold");
            JobStepOutcome::Stopped
        });
        assert_eq!(executor.run_once("dispatch-worker").unwrap_err().kind(), JobExecutorErrorKind::Queue);
        let held = queue.get(id).unwrap().unwrap();
        assert_dispatch_test_hold(&queue, &held);
        assert_eq!(queue.recover_startup(dispatch_test_now()).expect("second startup").inspected, 0);
        assert_eq!(queue.get(id).unwrap(), Some(held));
    }

    enqueue("stale-same-worker", JobStepReplayPolicy::Idempotent);
    let takeover = Arc::clone(&queue);
    let next_limits = limits.clone();
    let executor = dispatch_test_executor(&queue, &limits, move |context| {
        let binding = "a".repeat(64);
        context.bind_effect_checkpoint(&binding).expect("protected attempt one");
        let next = dispatch_test_now() + 31_000;
        let newer = takeover.claim(context.worker_id(), next, &next_limits)
            .expect("take over expired unfenced step").expect("next attempt");
        assert_eq!(newer.job.steps[0].attempt, 2);
        assert_eq!(context.bind_effect_checkpoint(&binding).unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
        assert_eq!(context.bind_effect_checkpoint_at(&binding, 3).unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
        assert_eq!(context.begin_effect_dispatch().unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
        assert_eq!(context.hold_for_reconciliation().unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
        let step = context.step().clone();
        assert_eq!(context.safe_point(step.progress, step.checkpoint_ref).unwrap_err().kind(),
            JobQueueErrorKind::LeaseRejected, "even the identical old checkpoint cannot acknowledge new control");
        JobStepOutcome::Stopped
    });
    assert_eq!(executor.run_once("dispatch-worker").unwrap_err().kind(),
        JobExecutorErrorKind::HandlerProtocolViolation);
    let newer = queue.get("stale-same-worker").unwrap().unwrap();
    assert_eq!(newer.steps[0].attempt, 2);
    assert!(!has_pending_effect_dispatch(&newer));
    assert_eq!(effect_checkpoint_binding(&newer.steps[0]), Some("a".repeat(64).as_str()));
    queue.complete_step(&newer.job_id, "dispatch-worker", newer.updated_at_unix_ms, newer.progress)
        .expect("finish valid new attempt");

    for (id, policy) in [("checkpointed-unchanged", JobStepReplayPolicy::Checkpointed),
        ("ordinary-nonreplayable", JobStepReplayPolicy::NonReplayable)] {
        enqueue(id, policy);
        let executor = dispatch_test_executor(&queue, &limits, move |context| {
            assert_eq!(context.begin_effect_dispatch().unwrap_err().kind(), JobQueueErrorKind::InvalidTransition);
            assert_eq!(context.hold_for_reconciliation().unwrap_err().kind(), JobQueueErrorKind::InvalidTransition);
            JobStepOutcome::Failed { error: dispatch_test_failure(context.job()), retry_after_ms: None }
        });
        assert!(executor.run_once("dispatch-worker").expect("ordinary failure"));
        let stored = queue.get(id).unwrap().unwrap();
        assert_eq!(stored.state, JobState::Failed);
        assert_eq!(stored.steps[0].replay_policy, policy);
        assert!(!has_pending_effect_dispatch(&stored));
    }

    enqueue("lease-expired-behind-row-lock", JobStepReplayPolicy::Idempotent);
    let (entered, enter) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    let (checked, check) = mpsc::channel();
    let executor = dispatch_test_executor(&queue, &limits, move |context| {
        entered.send(()).unwrap();
        released.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
        checked.send(context.begin_effect_dispatch().err().map(|error| error.kind())).unwrap();
        JobStepOutcome::Stopped
    });
    let worker = thread::spawn(move || executor.run_once("clock-worker"));
    enter.recv_timeout(Duration::from_secs(10)).expect("worker at dispatch");
    let mut blocking = catalog.connect(&target).expect("row lock connection");
    let mut witness = catalog.connect(&target).expect("independent lock witness");
    let mut lock = blocking.transaction().expect("row lock transaction");
    // Cross the lease deadline, not the runtime's independent 2s lock timeout.
    let expires_at: i64 = lock.query_one(
        "UPDATE yichen_jobs.queue SET lease_expires_at_unix_ms =
            floor(extract(epoch from clock_timestamp()) * 1000)::bigint + 900
         WHERE job_id = 'lease-expired-behind-row-lock' RETURNING lease_expires_at_unix_ms",
        &[],
    ).expect("hold queue row through expiry").get(0);
    release.send(()).unwrap();
    let blocked_before_expiry = loop {
        let row = witness.query_one(
            "SELECT cardinality(pg_blocking_pids($1)) > 0,
               floor(extract(epoch from clock_timestamp()) * 1000)::bigint < $2",
            &[&queue_pid, &expires_at],
        ).expect("observe row wait and database clock");
        let blocked: bool = row.get(0);
        let before_expiry: bool = row.get(1);
        if blocked || !before_expiry {
            break blocked && before_expiry;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(blocked_before_expiry, "dispatch must reach row lock before server expiry");
    witness.query_one(
        "SELECT pg_sleep(GREATEST(0::double precision,
            $1::bigint / 1000.0 - extract(epoch from clock_timestamp())) + 0.02)", &[&expires_at],
    ).expect("let database clock cross lease expiry");
    lock.commit().expect("release elapsed lease row");
    assert_eq!(check.recv_timeout(Duration::from_secs(10)).unwrap(), Some(JobQueueErrorKind::LeaseRejected));
    assert_eq!(worker.join().unwrap().unwrap_err().kind(), JobExecutorErrorKind::HandlerProtocolViolation);
    assert!(!has_pending_effect_dispatch(&queue.get("lease-expired-behind-row-lock").unwrap().unwrap()));
    drop((blocking, witness));
    drop(queue);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("stop owned fixture cluster");
}

fn exercise_bound_effect_checkpoints(queue: &Arc<PostgresJobQueue>, limits: &JobQueueLimits) {
    let binding = "a".repeat(64);
    let checkpoint = format!("yichen.jobs.effect_checkpoint.v1.{binding}");
    let dispatch = format!("yichen.jobs.effect_dispatch.v1.{binding}");
    for reference in [&checkpoint, &dispatch, &format!("{checkpoint}.01"), &format!("{dispatch}.7")] {
        let mut forged = job("forged-reference", "resource.effect_fixture", JobStepReplayPolicy::Checkpointed);
        forged.steps[0].checkpoint_ref = Some(reference.to_owned());
        assert_eq!(queue.enqueue(forged, dispatch_test_now()).unwrap_err().kind(),
            JobQueueErrorKind::InvalidRecord);
    }

    queue.enqueue(job("bound-not-sent", "resource.effect_fixture", JobStepReplayPolicy::Idempotent),
        dispatch_test_now()).expect("enqueue unbound work");
    let unfenced = Arc::clone(queue);
    let executor = dispatch_test_executor(queue, limits, move |context| {
        assert_eq!(context.bind_effect_checkpoint(&binding.to_uppercase()).unwrap_err().kind(),
            JobQueueErrorKind::InvalidRecord);
        assert_eq!(context.bind_effect_checkpoint_at(&binding, 0).unwrap_err().kind(),
            JobQueueErrorKind::InvalidRecord);
        let proposed = context.safe_point(context.step().progress.clone(), Some(checkpoint.clone()));
        assert_eq!(proposed.unwrap_err().kind(), JobQueueErrorKind::InvalidRecord);
        context.bind_effect_checkpoint(&binding).expect("named recovery checkpoint");
        let bound = context.job().clone();
        context.bind_effect_checkpoint(&binding).expect("same binding is a no-op");
        assert_eq!(context.job(), &bound);
        assert_eq!(effect_checkpoint_binding(context.step()), Some(binding.as_str()));
        assert_eq!(effect_checkpoint_revision(context.step()), None);
        assert_eq!(context.bind_effect_checkpoint_at(&binding, 1).unwrap_err().kind(),
            JobQueueErrorKind::InvalidTransition);
        assert_eq!(context.bind_effect_checkpoint(&"b".repeat(64)).unwrap_err().kind(),
            JobQueueErrorKind::InvalidTransition);
        assert_eq!(unfenced.safe_point("bound-not-sent", context.worker_id(), dispatch_test_now(),
            30_000, context.step().progress.clone(), Some(checkpoint.clone())).unwrap_err().kind(),
            JobQueueErrorKind::LeaseRejected, "the raw worker id does not own a reserved checkpoint");
        for replacement in ["ordinary-progress-ref".to_owned(), format!("{checkpoint}.1"), dispatch.clone()] {
            assert_eq!(context.safe_point(context.step().progress.clone(), Some(replacement)).unwrap_err().kind(),
                JobQueueErrorKind::InvalidRecord);
        }
        assert_eq!(context.safe_point(context.step().progress.clone(), Some(checkpoint.clone())).unwrap(),
            JobControl::Continue, "echoing own checkpoint is not a replacement");
        context.begin_effect_dispatch().expect("pending after bind");
        assert_eq!(context.step().checkpoint_ref.as_deref(), Some(dispatch.as_str()));
        assert_eq!(effect_checkpoint_binding(context.step()), None);
        assert_eq!(context.finish_effect_dispatch_at(0).unwrap_err().kind(), JobQueueErrorKind::InvalidRecord);
        context.finish_effect_dispatch().expect("the request was not sent");
        assert_eq!(context.step().checkpoint_ref.as_deref(), Some(checkpoint.as_str()));
        JobStepOutcome::Succeeded(TaskProgress::new(1, Some(1), None).unwrap())
    });
    assert!(executor.run_once("bound-worker").expect("bound no-send result"));
    let not_sent = queue.get("bound-not-sent").unwrap().unwrap();
    assert_eq!(not_sent.state, JobState::Succeeded);
    assert_eq!(effect_checkpoint_binding(&not_sent.steps[0]), Some("a".repeat(64).as_str()));
    assert_eq!(effect_checkpoint_revision(&not_sent.steps[0]), None);

    queue.enqueue(job("bound-pause", "resource.effect_fixture", JobStepReplayPolicy::Idempotent),
        dispatch_test_now()).expect("enqueue bound pause fixture");
    let control_queue = Arc::clone(queue);
    let resume_limits = limits.clone();
    let executor = dispatch_test_executor(queue, limits, move |context| {
        let binding = "c".repeat(64);
        context.bind_effect_checkpoint(&binding).expect("bind before dispatch");
        context.begin_effect_dispatch().expect("dispatch in scope");
        control_queue.request_pause("bound-pause", context.job().revision, dispatch_test_now())
            .expect("concurrent pause");
        context.finish_effect_dispatch_at(7).expect("record identity during pending pause");
        assert_eq!(context.job().state, JobState::PauseRequested);
        let step = context.step().clone();
        assert_eq!(context.safe_point(step.progress.clone(), step.checkpoint_ref.clone())
            .expect("acknowledge pause after finish"), JobControl::Paused);
        let now = dispatch_test_now();
        control_queue.resume("bound-pause", context.job().revision, now).expect("resume acknowledged pause");
        let resumed = control_queue.claim(context.worker_id(), now, &resume_limits)
            .expect("claim resumed lease").expect("same physical attempt");
        assert_eq!(resumed.job.steps[0].attempt, step.attempt);
        assert_eq!(context.bind_effect_checkpoint_at(&binding, 7).unwrap_err().kind(),
            JobQueueErrorKind::LeaseRejected);
        assert_eq!(context.begin_effect_dispatch().unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
        assert_eq!(context.safe_point(step.progress, step.checkpoint_ref).unwrap_err().kind(),
            JobQueueErrorKind::LeaseRejected, "paused context cannot ack a renewed lease even with the same attempt");
        JobStepOutcome::Stopped
    });
    assert!(executor.run_once("bound-worker").expect("synthetic pause and explicit resume"));
    let resumed = queue.get("bound-pause").unwrap().unwrap();
    assert_eq!(resumed.state, JobState::Running);
    assert_eq!(resumed.steps[0].attempt, 1);
    assert_eq!(effect_checkpoint_revision(&resumed.steps[0]), Some(7));
    queue.complete_step("bound-pause", "bound-worker", dispatch_test_now(), resumed.progress)
        .expect("finish fresh lease");

    const OLD: u64 = 16;
    const NEW: u64 = 17;
    let binding = "b".repeat(64);
    for (id, may_replay) in [("bound-durable-receipt", true), ("bound-receipt-lost", false),
        ("bound-explicit-hold", false)] {
        queue.enqueue(job(id, "resource.effect_fixture", JobStepReplayPolicy::Idempotent),
            dispatch_test_now()).expect("enqueue existing recovery identity");
        let recovery = Arc::clone(queue);
        let handler_binding = binding.clone();
        let executor = dispatch_test_executor(queue, limits, move |context| {
            let binding = handler_binding.as_str();
            context.bind_effect_checkpoint_at(binding, OLD).expect("inherit a durable old receipt");
            let initial = context.job().clone();
            context.bind_effect_checkpoint_at(binding, OLD).expect("same revision is a no-op");
            context.bind_effect_checkpoint(binding).expect("plain rebind preserves the floor");
            assert_eq!(context.job(), &initial);
            for replacement in [OLD - 1, OLD + 1] {
                assert_eq!(context.bind_effect_checkpoint_at(binding, replacement).unwrap_err().kind(),
                    JobQueueErrorKind::InvalidTransition);
            }
            if id == "bound-explicit-hold" {
                context.hold_for_reconciliation().expect("hold an older bound checkpoint before effect");
                return JobStepOutcome::Stopped;
            }
            context.begin_effect_dispatch().expect("start bound dispatch");
            assert_eq!(context.step().checkpoint_ref.as_deref(),
                Some(format!("yichen.jobs.effect_dispatch.v1.{binding}.{OLD}").as_str()));
            for revision in [OLD - 1, OLD] {
                assert_eq!(context.finish_effect_dispatch_at(revision).unwrap_err().kind(),
                    JobQueueErrorKind::InvalidTransition, "does not accept an older backup");
            }
            if may_replay {
                context.finish_effect_dispatch_at(NEW).expect("new durable receipt revision");
                assert_eq!(effect_checkpoint_revision(context.step()), Some(NEW));
            }
            let recovered = recovery.recover_startup(dispatch_test_now()).expect("simulate host crash");
            assert_eq!((recovered.requeued, recovered.failed), (if may_replay { 1 } else { 0 }, 0));
            if !may_replay {
                assert_eq!(context.finish_effect_dispatch_at(NEW).unwrap_err().kind(), JobQueueErrorKind::LeaseRejected);
            }
            JobStepOutcome::Stopped
        });
        let worked = executor.run_once("bound-worker");
        let stored = queue.get(id).unwrap().unwrap();
        if may_replay {
            assert_eq!(worked.unwrap_err().kind(), JobExecutorErrorKind::HandlerProtocolViolation);
            assert_eq!(stored.state, JobState::Queued);
            assert_eq!(effect_checkpoint_revision(&stored.steps[0]), Some(NEW));
            let binding = binding.clone();
            let resumed = dispatch_test_executor(queue, limits, move |context| {
                // The executor itself must echo this checkpoint on its initial safe point.
                assert_eq!(context.step().attempt, 2);
                assert_eq!(effect_checkpoint_binding(context.step()), Some(binding.as_str()));
                assert_eq!(effect_checkpoint_revision(context.step()), Some(NEW));
                context.begin_effect_dispatch().expect("preserve prior minimum on later dispatch");
                context.finish_effect_dispatch().expect("proven no send on later dispatch");
                assert_eq!(effect_checkpoint_revision(context.step()), Some(NEW));
                JobStepOutcome::Succeeded(TaskProgress::new(1, Some(1), None).unwrap())
            });
            assert!(resumed.run_once("bound-worker").expect("run resumed checkpoint"));
            let completed = queue.get(id).unwrap().unwrap();
            assert_eq!(completed.state, JobState::Succeeded);
            assert_eq!(effect_checkpoint_revision(&completed.steps[0]), Some(NEW));
        } else {
            assert_eq!(worked.is_ok(), id == "bound-explicit-hold");
            assert_dispatch_test_hold(queue, &stored);
            assert_eq!(stored.steps[0].checkpoint_ref.as_deref(),
                Some(format!("yichen.jobs.effect_dispatch.v1.{binding}.{OLD}").as_str()));
        }
    }
}

fn dispatch_test_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("fixture clock").as_millis() as u64
}

fn dispatch_test_cancellation(now: u64) -> JobCancellation {
    JobCancellation {
        requested_by: "person-01".to_owned(),
        requested_at_unix_ms: now,
        reason_key: Some("job.fixture.cancel".to_owned()),
    }
}

fn dispatch_test_failure(job: &JobRecord) -> ErrorEnvelope {
    ErrorEnvelope::new("job.fixture.uncertain", ErrorCategory::TemporarilyUnavailable, "error.job.fixture.uncertain",
        Retryability::Automatic, ErrorSeverity::Error, job.trace.trace_id.clone()).unwrap()
}

fn assert_dispatch_test_hold(queue: &PostgresJobQueue, job: &JobRecord) {
    assert!(has_pending_effect_dispatch(job));
    assert_eq!(job.state, JobState::Interrupted);
    assert_eq!(job.current_step_id.as_deref(), Some("step-01"));
    assert_eq!(job.steps[0].state, JobStepState::Interrupted);
    assert_eq!(job.steps[0].attempt, 1);
    assert_eq!(job.steps[0].replay_policy, JobStepReplayPolicy::NonReplayable);
    let now = dispatch_test_now().max(job.updated_at_unix_ms);
    assert_eq!(queue.resume(&job.job_id, job.revision, now).unwrap_err().kind(),
        JobQueueErrorKind::InvalidTransition);
    assert_eq!(queue.request_cancel(&job.job_id, job.revision, dispatch_test_cancellation(now), now)
        .unwrap_err().kind(), JobQueueErrorKind::InvalidTransition);
    assert_eq!(queue.get(&job.job_id).unwrap().as_ref(), Some(job));
}

struct DispatchTestHandler<F>(F, Arc<AtomicBool>);

// The executor intentionally catches panics. Do not let a failed assertion
// inside a handler pass for the deliberately injected post-dispatch panic.
struct DispatchTestExecutor(JobExecutor, Arc<AtomicBool>);

impl DispatchTestExecutor {
    fn run_once(&self, worker: &str) -> Result<bool, yichen_jobs::JobExecutorError> {
        let result = self.0.run_once(worker);
        assert!(!self.1.load(Ordering::Acquire), "unexpected fixture panic or cleanup");
        result
    }
}

impl<F: Fn(&mut JobExecutionContext) -> JobStepOutcome + Send + Sync + 'static> JobStepHandler
    for DispatchTestHandler<F>
{
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.0)(context))) {
            Ok(result) => result,
            Err(failure) => {
                if failure.downcast_ref::<&str>() != Some(&"synthetic panic after fencing dispatch") {
                    self.1.store(true, Ordering::Release);
                }
                std::panic::resume_unwind(failure)
            }
        }
    }

    fn cleanup(
        &self,
        job: &JobRecord,
        _step: &JobStep,
        _reason: JobCleanupReason,
    ) -> Result<(), Box<ErrorEnvelope>> {
        if has_pending_effect_dispatch(job) {
            self.1.store(true, Ordering::Release);
        }
        Ok(())
    }
}

fn dispatch_test_executor(
    queue: &Arc<PostgresJobQueue>,
    limits: &JobQueueLimits,
    execute: impl Fn(&mut JobExecutionContext) -> JobStepOutcome + Send + Sync + 'static,
) -> DispatchTestExecutor {
    let handlers = Arc::new(JobHandlerRegistry::default());
    let failed = Arc::new(AtomicBool::new(false));
    handlers.register("resource.effect_fixture", Arc::new(DispatchTestHandler(execute, failed.clone()))).expect("handler");
    DispatchTestExecutor(JobExecutor::new(Arc::clone(queue), handlers, limits.clone()).expect("executor"), failed)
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
