use super::*;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, JobCancellation,
    JobQueueLimits, JobStepState, Retryability, TaskProgress};
use yichen_jobs::{PostgresJobQueue, job_migration_set};
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};

const OWNER: &str = "external-access-owner";
const WORKSPACE: &str = "external-access-workspace";
const WORKER: &str = "external-access-worker";
const HISTORY_PER_WORKSPACE: i64 = 12_000;

struct TempRootGuard { base: PathBuf, root: PathBuf }

impl Drop for TempRootGuard {
    fn drop(&mut self) {
        if self.root.parent() == Some(self.base.as_path()) && self.root.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("yichen-external-access-pg-")) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub(in super::super) fn insert_run(writer: &mut postgres::Client, run: &FormalRunRecord) {
    let record = serde_json::to_value(run).expect("run record");
    writer.execute(
        "INSERT INTO yichen_xingshi.formal_runs
         (run_id,job_id,workspace_id,task_kind,period_key,generation,trigger_kind,status,
          timezone_name,window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,
          binding_version,prompt_bundle_hash,output_contract_version,route_json,revision,
          created_at_unix_ms,updated_at_unix_ms)
         SELECT value->>'run_id',value->>'job_id',value->>'workspace_id',value->>'task_kind',
                value->>'period_key',(value->>'generation')::bigint,value->>'trigger_kind',value->>'status',
                value->>'timezone_name',(value->>'window_start_unix_ms')::bigint,
                (value->>'window_end_exclusive_unix_ms')::bigint,value->>'graph_id',value->>'graph_hash',
                (value->>'binding_version')::integer,value->>'prompt_bundle_hash',
                (value->>'output_contract_version')::integer,value->'route',(value->>'revision')::bigint,
                (value->>'created_at_unix_ms')::bigint,(value->>'updated_at_unix_ms')::bigint
         FROM (SELECT $1::jsonb AS value) AS input",
        &[&record],
    ).expect("insert lifecycle run through the real schema");
}

fn seed_history(writer: &mut postgres::Client, now: u64, mut terminal_job: JobRecord) {
    terminal_job.state = JobState::Succeeded;
    terminal_job.current_step_id = None;
    terminal_job.progress = TaskProgress::new(5, Some(5), None).expect("terminal progress");
    for step in &mut terminal_job.steps {
        step.state = JobStepState::Succeeded;
        step.attempt = 1;
        step.progress = TaskProgress::new(1, Some(1), None).expect("step progress");
        step.started_at_unix_ms = Some(now);
        step.finished_at_unix_ms = Some(now);
    }
    terminal_job.validate().expect("valid terminal job template");
    let value = serde_json::to_value(terminal_job).expect("terminal job JSON");
    let kinds = ORGANIZATION_KINDS.map(str::to_owned).to_vec();
    let count = HISTORY_PER_WORKSPACE * 2;
    let timestamp = i64::try_from(now + 100_000).expect("history timestamp");
    writer.execute(
        "INSERT INTO yichen_xingshi.formal_runs
         (run_id,job_id,workspace_id,task_kind,period_key,generation,trigger_kind,status,
          timezone_name,window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,
          binding_version,prompt_bundle_hash,output_contract_version,route_json,revision,
          created_at_unix_ms,updated_at_unix_ms)
         SELECT 'history-run-'||item,'history-job-'||item,
                CASE WHEN item <= $1 THEN $2 ELSE 'external-access-other-workspace' END,
                ($3::text[])[1+((item-1)%6)::integer],
                CASE (item-1)%6 WHEN 3 THEN '2026-W01' WHEN 4 THEN '2026-01'
                     WHEN 5 THEN '2026' ELSE '2026-01-01' END,
                item,'manual','completed','UTC',1,2,'fixture-graph',repeat('a',64),1,
                repeat('b',64),1,'{}'::jsonb,1,$4+item,$4+item
         FROM generate_series(1,$5::bigint) AS item",
        &[&HISTORY_PER_WORKSPACE, &WORKSPACE, &kinds, &timestamp, &count],
    ).expect("seed 12k owned plus 12k foreign formal history rows");
    writer.execute(
        "INSERT INTO yichen_jobs.queue
         (job_id,workspace_id,state,record_json,revision,available_at_unix_ms,created_at_unix_ms,updated_at_unix_ms)
         SELECT run.job_id,run.workspace_id,'succeeded',
                $1::jsonb || jsonb_build_object('job_id',run.job_id,'workspace_id',run.workspace_id,
                  'job_type','xingshi.formal.'||run.task_kind,'created_by',$2::text,
                  'created_at_unix_ms',run.created_at_unix_ms,'updated_at_unix_ms',run.updated_at_unix_ms,
                  'revision',1),1,run.created_at_unix_ms,run.created_at_unix_ms,run.updated_at_unix_ms
         FROM yichen_xingshi.formal_runs AS run WHERE run.run_id LIKE 'history-run-%'",
        &[&value, &OWNER],
    ).expect("seed corresponding real queue history records");
    writer.batch_execute("ANALYZE yichen_xingshi.formal_runs; ANALYZE yichen_jobs.queue")
        .expect("analyze actual existing indexes, without adding an index");
}

fn snapshot(probe: &PostgresFormalScheduleProbe) -> (bool, String) {
    read_metadata_snapshot(probe, OWNER, WORKSPACE).expect("passive real PostgreSQL observation")
}

fn explain(writer: &mut postgres::Client, sql: &str, label: &str) -> Value {
    let kinds = ORGANIZATION_KINDS.map(str::to_owned).to_vec();
    let plan: Value = writer.query_one(
        &format!("EXPLAIN (ANALYZE, BUFFERS, VERBOSE, FORMAT JSON) {sql}"), &[&WORKSPACE, &kinds],
    ).expect("explain the actual production query").get(0);
    let execution_ms = plan[0]["Execution Time"].as_f64().expect("execution time");
    eprintln!("external_access_pg_explain {label}={plan}");
    assert!(execution_ms < 500.0, "{label} consumes too much of the 1000ms statement budget: {execution_ms}ms");
    assert_only_metadata_relations(&plan[0]["Plan"]);
    plan
}

fn assert_only_metadata_relations(node: &Value) {
    if let Some(relation) = node.get("Relation Name").and_then(Value::as_str) {
        assert!(matches!(relation, "formal_runs" | "queue"), "unexpected content relation {relation}");
    }
    if let Some(children) = node.get("Plans").and_then(Value::as_array) {
        for child in children { assert_only_metadata_relations(child); }
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; owns a fresh temporary cluster"]
fn external_access_real_postgres_old_followup_retry_history_cost_and_unknown() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"))
        .canonicalize().expect("runtime path");
    let base = std::env::temp_dir().canonicalize().expect("temporary base");
    let root = base.join(format!("yichen-external-access-pg-{}-{}", std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos()));
    fs::create_dir(&root).expect("create a new isolated test directory");
    let root = root.canonicalize().expect("resolved test root");
    assert_eq!(root.parent(), Some(base.as_path()));
    let _root_guard = TempRootGuard { base, root: root.clone() };
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("fixture credential");
    let cluster = root.join("cluster");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start only the fixture-owned PostgreSQL");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("fixture database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("temporary database");
    catalog.apply_migrations(&target, &job_migration_set().expect("jobs schema")).expect("jobs migration");
    catalog.apply_migrations(&target, &yichen_xingshi_runtime::xingshi_formal_migration_set()
        .expect("formal schema")).expect("actual formal schema and existing indexes");
    let mut writer = catalog.connect(&target).expect("fixture writer");
    let probe = PostgresFormalScheduleProbe::new(catalog.connect(&target).expect("independent observer"));
    let queue = PostgresJobQueue::new(catalog.connect(&target).expect("separate job mutation client"));
    assert_eq!(snapshot(&probe).0, false);

    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as u64 + 60_000;
    let mut run = super::super::tests::test_run();
    run.run_id = "original-cognition-run".to_owned();
    run.job_id = "original-cognition-job".to_owned();
    run.workspace_id = WORKSPACE.to_owned();
    run.task_kind = FormalTaskKind::DailyCognitionAndTemporaryKnowledge;
    run.period_key = "2026-10-14".to_owned();
    run.status = FormalRunStatus::Completed;
    let job = yichen_xingshi_runtime::build_formal_job(&run, ipc::fresh_trace().expect("trace"), OWNER)
        .expect("the actual five-step cognition job");
    seed_history(&mut writer, now, job.clone());
    insert_run(&mut writer, &run);
    assert!(!snapshot(&probe).0, "terminal run without an enqueued job is not unfinished");
    queue.enqueue(job, now).expect("enqueue the original job");
    assert!(snapshot(&probe).0, "a completed cognition run plus queued job stays locked");
    let limits = JobQueueLimits { max_concurrent: 1, lease_duration_ms: 10_000 };
    for index in 0..4 {
        let lease = queue.claim(WORKER, now, &limits).expect("claim original step").expect("step lease");
        assert_eq!(lease.job.job_id, run.job_id);
        queue.complete_step(&run.job_id, WORKER, now,
            TaskProgress::new(index + 1, Some(5), None).expect("progress")).expect("complete earlier step");
    }
    let lease = queue.claim(WORKER, now, &limits).expect("claim downstream finalize").expect("finalize lease");
    assert_eq!(lease.job.current_step_id.as_deref(), Some("05-finalize"));
    let step = lease.job.steps.last().expect("finalize step");
    let under_owned_fence = queue.with_owned_lease_fence(&run.job_id, WORKER, &step.step_id,
        step.attempt, now, || snapshot(&probe)).expect("observer independent of the execution client/row fence");
    assert!(under_owned_fence.0, "committed cognition with an applying job remains locked");
    let failure = ErrorEnvelope::new("fixture.reflection_apply_failed", ErrorCategory::DependencyUnavailable,
        "error.fixture.reflection_apply_failed", Retryability::AfterCondition, ErrorSeverity::Warning,
        lease.job.trace.trace_id.clone()).expect("retryable followup failure");
    let failed = queue.fail_step(&run.job_id, WORKER, now,
        failure, None).expect("settle only the downstream job as failed");
    assert!(!snapshot(&probe).0, "terminal failure unlocks the page without resetting cognition");
    assert!(super::super::cognition_followup_job_retryable(&failed), "the real host retry predicate accepts this original tail");
    let before = snapshot(&probe);
    let before_watermark: Value = serde_json::from_str(&before.1).expect("watermark");
    assert_eq!(before_watermark["run_count"], HISTORY_PER_WORKSPACE + 1);
    assert!(before.1.len() < 512, "constant-field token, independent of history/output rows");
    let history_plan = explain(&mut writer, HISTORY_WATERMARK_SQL, "history_12k_owned_12k_foreign");
    assert_eq!(history_plan[0]["Plan"]["Actual Rows"], 1);
    assert!(!HISTORY_WATERMARK_SQL.contains("record_json"), "watermark query must use only scalar columns");
    assert!(!history_plan[0]["Plan"]["Output"].to_string().contains("record_json"),
        "the aggregate must not return task JSON; verbose scans may list physical columns");
    let inactive_plan = explain(&mut writer, ACTIVE_METADATA_SQL, "inactive_12k_owned_12k_foreign");
    assert_eq!(inactive_plan[0]["Plan"]["Actual Rows"], 0);

    // Only the old queue row changes. Its wall clock regresses and every
    // historical latest timestamp remains fixed, so time-only/latest-run
    // observers would miss this entire between-observations retry.
    let retried = queue.retry_failed_xingshi_formal(&run.job_id, failed.revision, now - 1000)
        .expect("actual retry of the original old job, with a legal regressed clock");
    assert!(retried.updated_at_unix_ms < failed.updated_at_unix_ms);
    assert!(snapshot(&probe).0);
    let retry_lease = queue.claim(WORKER, now, &limits).expect("claim old followup retry").expect("retry lease");
    assert_eq!(retry_lease.job.current_step_id.as_deref(), Some("05-finalize"));
    assert_eq!(&retry_lease.job.steps[..4], &failed.steps[..4], "earlier completed work is retained");
    assert!(snapshot(&probe).0);
    let active_plan = explain(&mut writer, ACTIVE_METADATA_SQL, "completed_run_active_old_job");
    assert_eq!(active_plan[0]["Plan"]["Actual Rows"], 1);
    let paused_request = queue.request_pause(&run.job_id, retry_lease.job.revision, now).expect("pause request");
    assert!(snapshot(&probe).0, "logical pause_requested maps to persisted running, not unknown");
    let paused = queue.safe_point(&run.job_id, WORKER, now, 10_000, paused_request.progress, None).expect("safe pause");
    assert!(snapshot(&probe).0);
    let resumed = queue.resume(&run.job_id, paused.revision, now).expect("resume original tail");
    assert!(snapshot(&probe).0);
    let resumed_lease = queue.claim(WORKER, now, &limits).expect("reclaim original tail").expect("resumed lease");
    queue.complete_step(&run.job_id, WORKER, now, TaskProgress::new(5, Some(5), None)
        .expect("completed progress")).expect("successful downstream end");
    let after = snapshot(&probe);
    assert!(!after.0);
    assert_ne!(before.1, after.1, "an old non-latest job that starts and ends still invalidates data reads");
    let after_watermark: Value = serde_json::from_str(&after.1).expect("after watermark");
    for unchanged in ["run_count", "run_revision_sum", "run_updated_at", "job_count", "job_updated_at"] {
        assert_eq!(before_watermark[unchanged], after_watermark[unchanged], "{unchanged}");
    }
    assert_ne!(before_watermark["job_revision_sum"], after_watermark["job_revision_sum"]);
    let retained = writer.query_one("SELECT status,revision,created_at_unix_ms FROM yichen_xingshi.formal_runs WHERE run_id=$1",
        &[&run.run_id]).expect("unchanged cognition run");
    assert_eq!(retained.get::<_, String>(0), "completed");
    assert_eq!(retained.get::<_, i64>(1), run.revision as i64);
    assert_eq!(retained.get::<_, i64>(2), run.created_at_unix_ms as i64);

    let mut samples = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        assert_eq!(snapshot(&probe), after);
        samples.push(started.elapsed().as_micros() as u64);
    }
    eprintln!("external_access_pg_measurement={}", json!({"history_per_workspace": HISTORY_PER_WORKSPACE,
        "workspaces": 2, "total_history_runs": HISTORY_PER_WORKSPACE * 2, "live_old_run_rows": 1,
        "token_bytes": after.1.len(), "snapshot_micros": samples}));
    assert!(samples.iter().all(|micros| *micros < 750_000), "passive two-query snapshot has insufficient timeout headroom");

    let busy = probe.client.lock().expect("hold only the observation mutex");
    let started = Instant::now();
    assert_eq!(read_metadata_snapshot(&probe, OWNER, WORKSPACE), Err(UNKNOWN));
    assert!(started.elapsed() < Duration::from_millis(50), "observer must never wait for its client");
    drop(busy);
    let mut lock = writer.transaction().expect("isolated schema-lock failure");
    lock.batch_execute("LOCK TABLE yichen_jobs.queue IN ACCESS EXCLUSIVE MODE").expect("fixture-only lock");
    assert_eq!(read_metadata_snapshot(&probe, OWNER, WORKSPACE), Err(UNKNOWN));
    lock.rollback().expect("release isolated schema lock");
    assert_eq!(snapshot(&probe), after);
    writer.batch_execute("ALTER TABLE yichen_jobs.queue RENAME TO fixture_temporarily_unavailable_queue")
        .expect("fixture-only unavailable query relation");
    assert_eq!(read_metadata_snapshot(&probe, OWNER, WORKSPACE), Err(UNKNOWN));
    writer.batch_execute("ALTER TABLE yichen_jobs.fixture_temporarily_unavailable_queue RENAME TO queue")
        .expect("restore fixture-only query relation");
    assert_eq!(snapshot(&probe), after);

    let mut pending = run.clone();
    pending.run_id = "pending-before-enqueue".to_owned(); pending.job_id = "pending-job".to_owned();
    pending.period_key = "2026-10-15".to_owned(); pending.status = FormalRunStatus::Pending;
    insert_run(&mut writer, &pending);
    assert!(snapshot(&probe).0, "claim before enqueue is already locked");
    writer.execute("UPDATE yichen_xingshi.formal_runs SET status='cancelled',revision=revision+1 WHERE run_id=$1",
        &[&pending.run_id]).expect("finish fixture pending claim");
    let mut cancelled = run.clone();
    cancelled.run_id = "completed-with-cancelled-tail".to_owned(); cancelled.job_id = "cancelled-tail-job".to_owned();
    cancelled.period_key = "2026-10-16".to_owned();
    insert_run(&mut writer, &cancelled);
    queue.enqueue(yichen_xingshi_runtime::build_formal_job(&cancelled, ipc::fresh_trace().expect("cancel trace"), OWNER)
        .expect("cancel tail job"), now).expect("cancel tail enqueue");
    writer.execute("UPDATE yichen_jobs.queue SET record_json=record_json||jsonb_build_object('created_by','other-owner') WHERE job_id=$1",
        &[&cancelled.job_id]).expect("fixture-only owner mismatch");
    assert_eq!(read_metadata_snapshot(&probe, OWNER, WORKSPACE), Err(UNKNOWN));
    writer.execute("UPDATE yichen_jobs.queue SET record_json=record_json||jsonb_build_object('created_by',$2::text) WHERE job_id=$1",
        &[&cancelled.job_id, &OWNER]).expect("restore fixture owner");
    assert!(snapshot(&probe).0);
    let cancel_lease = queue.claim(WORKER, now, &limits).expect("claim cancel case").expect("cancel lease");
    let cancel_requested = queue.request_cancel(&cancelled.job_id, cancel_lease.job.revision,
        JobCancellation { requested_by: OWNER.to_owned(), requested_at_unix_ms: now, reason_key: None }, now)
        .expect("cancel request");
    assert!(snapshot(&probe).0, "cancel_requested is still unfinished");
    queue.safe_point(&cancelled.job_id, WORKER, now, 10_000, cancel_requested.progress, None)
        .expect("settle cancellation at safe point");
    assert!(!snapshot(&probe).0, "terminal cancelled tail opens access");

    writer.execute("UPDATE yichen_xingshi.formal_runs SET status='pending',revision=revision+1
        WHERE run_id IN (SELECT run_id FROM yichen_xingshi.formal_runs
        WHERE workspace_id=$1 AND run_id LIKE 'history-run-%' ORDER BY run_id LIMIT 65)",
        &[&WORKSPACE]).expect("fixture-only excessive active claims");
    assert_eq!(read_metadata_snapshot(&probe, OWNER, WORKSPACE), Err(UNKNOWN), "bounded active output is not silently truncated");

    drop(resumed); drop(resumed_lease); drop(queue); drop(probe); drop(writer); drop(catalog);
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).expect("stop only owned fixture cluster");
}
