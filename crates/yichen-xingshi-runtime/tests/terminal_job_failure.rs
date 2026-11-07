use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobQueueLimits, JobState, Retryability,
    TaskProgress, TraceContext,
};
use yichen_jobs::{PostgresJobQueue, job_migration_set};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    ClaimPeriodRequest, FinishStepRequest, FormalExecutionLeaseFence, FormalMemoryM01PageRequest,
    FormalRunStatus, FormalStepKind, FormalStepStatus, FormalTaskKind, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiFormalStore, StartStepRequest, UpsertFormalSettingsRequest,
    XINGSHI_FORMAL_BINDING_PROFILE_ID, enqueue_formal_job, xingshi_formal_migration_set,
};

fn seed_staged_payload(
    inspect: &mut postgres::Client,
    workspace_id: &str,
    run_id: &str,
    now_unix_ms: u64,
) {
    let step_id = "04-contribution-commit";
    let commit_id = format!("commit-staged-{run_id}");
    let payload_sha256 = "f".repeat(64);
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_steps
                (run_id, step_id, step_kind, status, attempt, input_sha256, output_sha256,
                 input_artifact_refs_json, started_at_unix_ms, finished_at_unix_ms)
             VALUES ($1, $2, 'contribution_commit', 'completed', 1, $3, $3, '[]'::jsonb,
                     $4, $4)",
            &[&run_id, &step_id, &payload_sha256, &(now_unix_ms as i64)],
        )
        .expect("seed staged contribution step");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.commit_receipts
                (commit_id, run_id, step_id, output_sha256, row_counts_json, commit_sha256,
                 committed_at_unix_ms)
             VALUES ($1, $2, $3, $4, '{}'::jsonb, $4, $5)",
            &[
                &commit_id,
                &run_id,
                &step_id,
                &payload_sha256,
                &(now_unix_ms as i64),
            ],
        )
        .expect("seed staged commit receipt");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_staged_commit_payloads
                (commit_id, run_id, workspace_id, proposal_envelopes_json, payload_sha256,
                 expected_cognition_epoch, staged_at_unix_ms)
             VALUES ($1, $2, $3, '[]'::jsonb, $4, NULL, $5)",
            &[
                &commit_id,
                &run_id,
                &workspace_id,
                &payload_sha256,
                &(now_unix_ms as i64),
            ],
        )
        .expect("seed staged payload");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn terminal_job_failure_is_atomic_scoped_and_retry_fenced() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .as_millis() as u64;
    let root =
        std::env::temp_dir().join(format!("yichen-terminal-job-{}-{now}", std::process::id()));
    std::fs::create_dir_all(&root).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let root = root.canonicalize().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .initialize(&credential)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    manager.start().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let catalog = manager.database_catalog().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let key = WorkspaceDatabaseKey::new("7".repeat(32)).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    catalog
        .apply_migrations(&target, &xingshi_formal_migration_set().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"))
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    catalog
        .apply_migrations(&target, &job_migration_set().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"))
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"));
    let queue = PostgresJobQueue::new(catalog.connect(&target).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"));
    let mut inspect = catalog.connect(&target).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let workspace = "workspace-terminal-job";
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: workspace.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let page = FormalMemoryM01PageRequest {
        workspace_id: workspace.to_owned(),
        write_lease_id: "m01-test-lease".to_owned(),
        source_cursor: 1,
        next_source_cursor: 1,
        source_high_watermark: 1,
        entries: vec![],
        ingested_at_unix_ms: now,
    };
    let contended = store.ingest_formal_memory_page(page.clone()).expect_err("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to return an error");
    assert_eq!(
        contended.diagnostic_code(),
        "xingshi.organizer.write_lease_contended"
    );
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(),
            lease_id: page.write_lease_id.clone(),
            holder_id: "m01-test-holder".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms: now,
        })
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let mismatch = store.ingest_formal_memory_page(page).expect_err("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to return an error");
    assert_eq!(mismatch.diagnostic_code(), "xingshi.formal.conflict");
    let run = store
        .claim_period(ClaimPeriodRequest {
            source_selection: None,
            run_id: "run-terminal-job".to_owned(),
            job_id: "job-terminal-job".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: FormalTaskKind::DailyEvent,
            period_key: "2026-08-30".to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "UTC".to_owned(),
            window_start_unix_ms: 1_788_048_000_000,
            window_end_exclusive_unix_ms: 1_788_134_400_000,
            graph_id: "terminal-test".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id":"test", "model_id":"test", "generation":1}),
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: now,
        })
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .run;
    let head_before: serde_json::Value = inspect
        .query_one(
            "SELECT to_jsonb(head) FROM yichen_xingshi.formal_period_heads head",
            &[],
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .get(0);
    let trace = TraceContext::root("c".repeat(32), "d".repeat(16)).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    enqueue_formal_job(&queue, &run, trace.clone(), "test-person", now).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let limits = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 60_000,
    };
    let first = queue
        .claim("worker-first", now + 1, &limits)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let step_id = first.job.current_step_id.clone().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let start = |worker: &str, attempt: u32, at: u64| {
        store
            .start_step_fenced(
                StartStepRequest {
                    run_id: run.run_id.clone(),
                    step_id: step_id.clone(),
                    step_kind: FormalStepKind::Preflight,
                    attempt,
                    input_sha256: "e".repeat(64),
                    input_artifact_refs: vec!["checkpoint-original".to_owned()],
                    now_unix_ms: at,
                },
                &FormalExecutionLeaseFence {
                    job_id: run.job_id.clone(),
                    worker_id: worker.to_owned(),
                    step_id: step_id.clone(),
                    step_kind: FormalStepKind::Preflight,
                    attempt,
                },
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    };
    start("worker-first", 1, now + 2);
    assert!(
        !store
            .reconcile_terminal_job_failure(workspace, &run.run_id, first.job.revision, now + 3)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    let automatic_failure = ErrorEnvelope::new(
        "xingshi.formal.model_output_retryable",
        ErrorCategory::TemporarilyUnavailable,
        "error.xingshi.formal.model_output_retryable",
        Retryability::Automatic,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let automatic_failed = queue
        .fail_step(
            &run.job_id,
            "worker-first",
            now + 4,
            automatic_failure,
            Some(now + 30_004),
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(automatic_failed.state, JobState::Queued);
    assert!(
        !store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                automatic_failed.revision,
                now + 5,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    assert_eq!(
        store.get_run(&run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").status,
        FormalRunStatus::Running
    );
    let formal_step = inspect
        .query_one(
            "SELECT status, attempt FROM yichen_xingshi.formal_steps WHERE run_id = $1 AND step_id = $2",
            &[&run.run_id, &step_id],
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(formal_step.get::<_, String>("status"), "running");
    assert_eq!(formal_step.get::<_, i32>("attempt"), 1);
    let retry_base = now + 30_000;
    queue
        .claim("worker-retry", retry_base + 5, &limits)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    start("worker-retry", 2, retry_base + 6);
    assert_eq!(
        store.get_run(&run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").status,
        FormalRunStatus::Running
    );
    let failure = || {
        ErrorEnvelope::new(
            "xingshi.formal.model_protocol_invalid",
            ErrorCategory::Validation,
            "error.xingshi.formal.model_protocol_invalid",
            Retryability::Manual,
            ErrorSeverity::Warning,
            trace.trace_id.clone(),
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    };
    let failed = queue
        .fail_step(&run.job_id, "worker-retry", retry_base + 7, failure(), None)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert!(
        store
            .cancel_failed_job_run(
                &run.run_id,
                failed.revision - 1,
                "manual-refreeze",
                retry_base + 8,
            )
            .is_err()
    );
    assert!(
        store
            .reconcile_terminal_job_failure(
                "other-workspace",
                &run.run_id,
                failed.revision,
                retry_base + 8
            )
            .is_err()
    );
    assert!(
        !store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                failed.revision - 1,
                retry_base + 8,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );

    // A retry that wins the queue lock must not be terminalized from an old snapshot.
    queue
        .retry_failed_xingshi_formal(&run.job_id, failed.revision, retry_base + 9)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert!(
        store
            .cancel_failed_job_run(
                &run.run_id,
                failed.revision,
                "manual-refreeze",
                retry_base + 10,
            )
            .is_err()
    );
    assert!(
        !store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                failed.revision,
                retry_base + 10,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    let second = queue
        .claim("worker-second", retry_base + 11, &limits)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    start("worker-second", 3, retry_base + 12);
    assert!(
        !store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                second.job.revision,
                retry_base + 13,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    let failed = queue
        .fail_step(
            &run.job_id,
            "worker-second",
            retry_base + 14,
            failure(),
            None,
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert!(
        store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                failed.revision,
                retry_base + 15,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    let terminal = store.get_run(&run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(terminal.status, FormalRunStatus::Failed);
    assert_eq!(
        terminal.error_code.as_deref(),
        Some("xingshi.formal.model_protocol_invalid")
    );
    assert!(
        !store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                failed.revision,
                retry_base + 16,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    assert_eq!(
        store.get_run(&run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").revision,
        terminal.revision
    );
    let step = inspect.query_one(
        "SELECT status, attempt, input_artifact_refs_json FROM yichen_xingshi.formal_steps WHERE run_id = $1 AND step_id = $2",
        &[&run.run_id, &step_id],
    ).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(step.get::<_, String>("status"), "failed");
    assert_eq!(step.get::<_, i32>("attempt"), 3);
    assert_eq!(
        step.get::<_, serde_json::Value>("input_artifact_refs_json"),
        json!(["checkpoint-original"])
    );
    for table in [
        "run_receipts",
        "organizer_receipts",
        "formal_memory_m01_watermarks",
    ] {
        let count: i64 = inspect
            .query_one(&format!("SELECT count(*) FROM yichen_xingshi.{table}"), &[])
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .get(0);
        assert_eq!(count, 0, "failure reconciliation must not advance {table}");
    }
    let head_after: serde_json::Value = inspect
        .query_one(
            "SELECT to_jsonb(head) FROM yichen_xingshi.formal_period_heads head",
            &[],
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .get(0);
    assert_eq!(head_before, head_after);
    // A real subsequent queue owner can retry the failed formal step normally.
    queue
        .retry_failed_xingshi_formal(&run.job_id, failed.revision, retry_base + 17)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    queue
        .claim("worker-third", retry_base + 18, &limits)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    start("worker-third", 4, retry_base + 19);
    assert_eq!(
        store.get_run(&run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").status,
        FormalRunStatus::Running
    );
    // Model a valid staged commit that predated the terminal queue failure.
    // Failure reconciliation must retain it so the same run can still be
    // explicitly replayed; only explicit cancellation may discard it.
    seed_staged_payload(&mut inspect, workspace, &run.run_id, retry_base + 20);
    let recovery_at = retry_base + 60_020;
    let recovered = queue.recover_expired(recovery_at).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(recovered.failed, 1);
    let exhausted = queue.get(&run.job_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert!(
        store
            .reconcile_terminal_job_failure(
                workspace,
                &run.run_id,
                exhausted.revision,
                recovery_at + 1,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    );
    assert_eq!(
        store
            .get_run(&run.run_id)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .error_code
            .as_deref(),
        Some("job.interrupted_non_replayable"),
    );
    let staged_after_terminal_failure: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id = $1",
            &[&run.run_id],
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .get(0);
    assert_eq!(staged_after_terminal_failure, 1);
    let cancelled = store
        .cancel_failed_job_run(
            &run.run_id,
            exhausted.revision,
            "manual-refreeze",
            recovery_at + 2,
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(cancelled.status, FormalRunStatus::Cancelled);
    let staged_after_cancellation: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id = $1",
            &[&run.run_id],
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .get(0);
    assert_eq!(staged_after_cancellation, 0);
    assert_eq!(
        queue.get(&run.job_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").revision,
        exhausted.revision
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.run_receipts WHERE run_id=$1",
                &[&run.run_id]
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .get::<_, i64>(0),
        0
    );
    // The owner may be cancelled during preparation, before its formal step
    // exists. Completed predecessors must not hide this terminal queue failure.
    for (index, failed_step_id) in ["02-source-manifest", "03-daily-event"].iter().enumerate() {
        let at = now + 70_000 + index as u64 * 1_000;
        let prepared_run = store
            .claim_period(ClaimPeriodRequest {
                source_selection: None,
                run_id: format!("run-before-step-{index}"),
                job_id: format!("job-before-step-{index}"),
                workspace_id: workspace.to_owned(),
                task_kind: FormalTaskKind::DailyEvent,
                period_key: format!("2026-09-0{}", index + 1),
                trigger_kind: "manual".to_owned(),
                timezone_name: "UTC".to_owned(),
                window_start_unix_ms: run.window_start_unix_ms + (index as u64 + 2) * 86_400_000,
                window_end_exclusive_unix_ms: run.window_end_exclusive_unix_ms
                    + (index as u64 + 2) * 86_400_000,
                graph_id: run.graph_id.clone(),
                graph_hash: run.graph_hash.clone(),
                binding_version: run.binding_version,
                prompt_bundle_hash: run.prompt_bundle_hash.clone(),
                output_contract_version: run.output_contract_version,
                route: run.route.clone(),
                supersession_kind: None,
                supersedes_run_id: None,
                source_fingerprint_sha256: None,
                now_unix_ms: at,
            })
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .run;
        enqueue_formal_job(&queue, &prepared_run, trace.clone(), "test-person", at).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        for (ordinal, kind) in [FormalStepKind::Preflight, FormalStepKind::SourceManifest]
            .into_iter()
            .take(index + 1)
            .enumerate()
        {
            let lease = queue
                .claim("worker-prepare", at + ordinal as u64 * 10 + 1, &limits)
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
            let predecessor_id = lease.job.current_step_id.expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
            let fence = FormalExecutionLeaseFence {
                job_id: prepared_run.job_id.clone(),
                worker_id: "worker-prepare".to_owned(),
                step_id: predecessor_id.clone(),
                step_kind: kind,
                attempt: 1,
            };
            store
                .start_step_fenced(
                    StartStepRequest {
                        run_id: prepared_run.run_id.clone(),
                        step_id: predecessor_id.clone(),
                        step_kind: kind,
                        attempt: 1,
                        input_sha256: "e".repeat(64),
                        input_artifact_refs: vec![],
                        now_unix_ms: at + ordinal as u64 * 10 + 2,
                    },
                    &fence,
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
            store
                .finish_step_fenced(
                    FinishStepRequest {
                        run_id: prepared_run.run_id.clone(),
                        step_id: predecessor_id,
                        attempt: 1,
                        input_sha256: "e".repeat(64),
                        status: FormalStepStatus::Completed,
                        output_sha256: Some("f".repeat(64)),
                        output_artifact_ref: None,
                        beichen_run_id: None,
                        error_code: None,
                        now_unix_ms: at + ordinal as u64 * 10 + 3,
                    },
                    &fence,
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
            queue
                .complete_step(
                    &prepared_run.job_id,
                    "worker-prepare",
                    at + ordinal as u64 * 10 + 4,
                    TaskProgress::new(1, Some(1), None).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"),
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        }
        let lease = queue
            .claim("worker-before-step", at + 30, &limits)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        assert_eq!(lease.job.current_step_id.as_deref(), Some(*failed_step_id));
        assert!(
            !store
                .reconcile_terminal_job_failure(
                    workspace,
                    &prepared_run.run_id,
                    lease.job.revision,
                    at + 31
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        );
        queue
            .fail_step(
                &prepared_run.job_id,
                "worker-before-step",
                at + 32,
                ErrorEnvelope::new(
                    "job.interrupted_non_replayable",
                    ErrorCategory::Conflict,
                    "error.job.interrupted_non_replayable",
                    Retryability::Manual,
                    ErrorSeverity::Warning,
                    trace.trace_id.clone(),
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"),
                None,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        let failed = queue.get(&prepared_run.job_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        assert!(
            !store
                .reconcile_terminal_job_failure(
                    workspace,
                    &prepared_run.run_id,
                    failed.revision - 1,
                    at + 33
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        );
        assert!(
            store
                .reconcile_terminal_job_failure(
                    "wrong-workspace",
                    &prepared_run.run_id,
                    failed.revision,
                    at + 33
                )
                .is_err()
        );
        assert!(
            store
                .reconcile_terminal_job_failure(
                    workspace,
                    &prepared_run.run_id,
                    failed.revision,
                    at + 34
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        );
        let closed = store.get_run(&prepared_run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        assert_eq!(closed.status, FormalRunStatus::Failed);
        assert_eq!(
            closed.error_code.as_deref(),
            Some("job.interrupted_non_replayable")
        );
        assert!(
            !store
                .reconcile_terminal_job_failure(
                    workspace,
                    &prepared_run.run_id,
                    failed.revision,
                    at + 35
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        );
        let rows = inspect
            .query(
                "SELECT status FROM yichen_xingshi.formal_steps WHERE run_id = $1",
                &[&prepared_run.run_id],
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        assert_eq!(rows.len(), index + 1);
        assert!(
            rows.iter()
                .all(|row| row.get::<_, String>("status") == "completed")
        );
        queue
            .retry_failed_xingshi_formal(&prepared_run.job_id, failed.revision, at + 36)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        let retry = queue
            .claim("worker-resumed", at + 37, &limits)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        assert_eq!(retry.job.current_step_id.as_deref(), Some(*failed_step_id));
        let kind = if index == 0 {
            FormalStepKind::SourceManifest
        } else {
            FormalStepKind::DailyEvent
        };
        store
            .start_step_fenced(
                StartStepRequest {
                    run_id: prepared_run.run_id.clone(),
                    step_id: (*failed_step_id).to_owned(),
                    step_kind: kind,
                    attempt: 2,
                    input_sha256: "e".repeat(64),
                    input_artifact_refs: vec![],
                    now_unix_ms: at + 38,
                },
                &FormalExecutionLeaseFence {
                    job_id: prepared_run.job_id.clone(),
                    worker_id: "worker-resumed".to_owned(),
                    step_id: (*failed_step_id).to_owned(),
                    step_kind: kind,
                    attempt: 2,
                },
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        assert_eq!(
            store.get_run(&prepared_run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").status,
            FormalRunStatus::Running
        );
        queue
            .fail_step(
                &prepared_run.job_id,
                "worker-resumed",
                at + 39,
                ErrorEnvelope::new(
                    "xingshi.test_failure",
                    ErrorCategory::Validation,
                    "error.xingshi.test_failure",
                    Retryability::Manual,
                    ErrorSeverity::Warning,
                    trace.trace_id.clone(),
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed"),
                None,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    }
    let protected_tables = [
        "run_receipts",
        "organizer_receipts",
        "formal_memory_m01_watermarks",
    ];
    let protected_rows_before = protected_tables
        .iter()
        .map(|table| {
            inspect
                .query_one(
                    &format!(
                        "SELECT COALESCE(jsonb_agg(to_jsonb(row) ORDER BY to_jsonb(row)::text), '[]'::jsonb)
                         FROM yichen_xingshi.{table} row"
                    ),
                    &[],
                )
                .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
                .get::<_, serde_json::Value>(0)
        })
        .collect::<Vec<_>>();

    // A retryable automatic error is retried only inside the bounded queue
    // attempt budget. Once attempt three fails, the queue and formal run must
    // converge to Failed; only the explicit retry API may open attempt four.
    let automatic_run = store
        .claim_period(ClaimPeriodRequest {
            source_selection: None,
            run_id: "run-automatic-exhaustion".to_owned(),
            job_id: "job-automatic-exhaustion".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: FormalTaskKind::DailyEvent,
            period_key: "2026-09-03".to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "UTC".to_owned(),
            window_start_unix_ms: run.window_start_unix_ms + 4 * 86_400_000,
            window_end_exclusive_unix_ms: run.window_end_exclusive_unix_ms + 4 * 86_400_000,
            graph_id: run.graph_id.clone(),
            graph_hash: run.graph_hash.clone(),
            binding_version: run.binding_version,
            prompt_bundle_hash: run.prompt_bundle_hash.clone(),
            output_contract_version: run.output_contract_version,
            route: run.route.clone(),
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: now + 100_000,
        })
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .run;
    enqueue_formal_job(
        &queue,
        &automatic_run,
        trace.clone(),
        "test-person",
        now + 100_001,
    )
    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    let automatic_failure = || {
        ErrorEnvelope::new(
            "xingshi.formal.model_output_retryable",
            ErrorCategory::TemporarilyUnavailable,
            "error.xingshi.formal.model_output_retryable",
            Retryability::Automatic,
            ErrorSeverity::Warning,
            trace.trace_id.clone(),
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
    };
    let mut automatic_step_id = None;
    for attempt in 1_u32..=3 {
        let attempt_base = now + 100_000 + u64::from(attempt) * 40_000;
        let worker_id = format!("worker-auto-exhaustion-{attempt}");
        let lease = queue
            .claim(&worker_id, attempt_base + 1, &limits)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        let step_id = lease.job.current_step_id.clone().expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        if let Some(previous_step_id) = &automatic_step_id {
            assert_eq!(previous_step_id, &step_id);
        } else {
            automatic_step_id = Some(step_id.clone());
        }
        let fence = FormalExecutionLeaseFence {
            job_id: automatic_run.job_id.clone(),
            worker_id: worker_id.clone(),
            step_id: step_id.clone(),
            step_kind: FormalStepKind::Preflight,
            attempt,
        };
        store
            .start_step_fenced(
                StartStepRequest {
                    run_id: automatic_run.run_id.clone(),
                    step_id: step_id.clone(),
                    step_kind: FormalStepKind::Preflight,
                    attempt,
                    input_sha256: "e".repeat(64),
                    input_artifact_refs: vec![],
                    now_unix_ms: attempt_base + 2,
                },
                &fence,
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        let failed = queue
            .fail_step(
                &automatic_run.job_id,
                &worker_id,
                attempt_base + 3,
                automatic_failure(),
                Some(attempt_base + 10),
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
        if attempt < 3 {
            assert_eq!(failed.state, JobState::Queued);
            assert!(
                !store
                    .reconcile_terminal_job_failure(
                        workspace,
                        &automatic_run.run_id,
                        failed.revision,
                        attempt_base + 4,
                    )
                    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            );
            assert_eq!(
                store
                    .get_run(&automatic_run.run_id)
                    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
                    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
                    .status,
                FormalRunStatus::Running
            );
        } else {
            assert_eq!(failed.state, JobState::Failed);
            assert!(
                store
                    .reconcile_terminal_job_failure(
                        workspace,
                        &automatic_run.run_id,
                        failed.revision,
                        attempt_base + 4,
                    )
                    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            );
            let terminal = store.get_run(&automatic_run.run_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
            assert_eq!(terminal.status, FormalRunStatus::Failed);
            assert_eq!(
                terminal.error_code.as_deref(),
                Some("xingshi.formal.model_output_retryable")
            );
            assert!(
                !store
                    .reconcile_terminal_job_failure(
                        workspace,
                        &automatic_run.run_id,
                        failed.revision,
                        attempt_base + 5,
                    )
                    .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            );
        }
    }
    let exhausted = queue.get(&automatic_run.job_id).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed").expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(exhausted.state, JobState::Failed);
    assert_eq!(exhausted.steps[0].attempt, 3);
    assert_eq!(exhausted.steps[0].max_attempts, 3);
    assert!(
        queue
            .claim("worker-auto-no-revival", now + 300_000, &limits)
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .is_none()
    );
    let automatic_step_id = automatic_step_id.expect("automatic step id");
    let automatic_formal_step = inspect
        .query_one(
            "SELECT status, attempt FROM yichen_xingshi.formal_steps
             WHERE run_id = $1 AND step_id = $2",
            &[&automatic_run.run_id, &automatic_step_id],
        )
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(automatic_formal_step.get::<_, String>("status"), "failed");
    assert_eq!(automatic_formal_step.get::<_, i32>("attempt"), 3);

    let retried = queue
        .retry_failed_xingshi_formal(&automatic_run.job_id, exhausted.revision, now + 300_001)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(retried.state, JobState::Queued);
    assert_eq!(retried.steps[0].attempt, 3);
    assert_eq!(retried.steps[0].max_attempts, 4);
    let fourth = queue
        .claim("worker-auto-explicit-four", now + 300_002, &limits)
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
        .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    assert_eq!(fourth.job.steps[0].attempt, 4);
    assert_eq!(fourth.job.steps[0].max_attempts, 4);

    for (table, before) in protected_tables.iter().zip(protected_rows_before) {
        let after: serde_json::Value = inspect
            .query_one(
                &format!(
                    "SELECT COALESCE(jsonb_agg(to_jsonb(row) ORDER BY to_jsonb(row)::text), '[]'::jsonb)
                     FROM yichen_xingshi.{table} row"
                ),
                &[],
            )
            .expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed")
            .get(0);
        assert_eq!(after, before, "automatic failure must not change {table}");
    }
    drop(inspect);
    drop(queue);
    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
    std::fs::remove_dir_all(&root).expect("terminal_job_failure::terminal_job_failure_is_atomic_scoped_and_retry_fenced: expected the operation to succeed");
}
