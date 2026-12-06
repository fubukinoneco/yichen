use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use yichen_contracts::{
    ErrorCategory, ErrorEnvelope, ErrorSeverity, JobQueueLimits, JobState, Retryability,
    TraceContext,
};
use yichen_jobs::{PostgresJobQueue, job_migration_set};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BindOrganizerPlanRunRequest, ClaimNextOrganizerPlanRequest, ClaimPeriodRequest,
    EnsureOrganizerPlanRequest, FormalRunStatus, FormalTaskKind,
    OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON, OfflineRepairFormalSettlementRequest,
    OrganizerPlanStatus, OrganizerTaskKind, PostgresXingshiFormalStore,
    SettleFormalOrganizerPlanRequest, UpsertFormalSettingsRequest,
    XINGSHI_FORMAL_BINDING_PROFILE_ID, enqueue_formal_job, xingshi_formal_migration_set,
};

fn claim_daily(
    store: &PostgresXingshiFormalStore,
    workspace_id: &str,
    run_id: &str,
    job_id: &str,
    period_key: &str,
    now_unix_ms: u64,
) -> yichen_xingshi_runtime::FormalRunRecord {
    claim_daily_with_trigger(
        store,
        workspace_id,
        run_id,
        job_id,
        period_key,
        "scheduled",
        now_unix_ms,
    )
}

fn claim_daily_with_trigger(
    store: &PostgresXingshiFormalStore,
    workspace_id: &str,
    run_id: &str,
    job_id: &str,
    period_key: &str,
    trigger_kind: &str,
    now_unix_ms: u64,
) -> yichen_xingshi_runtime::FormalRunRecord {
    store
        .claim_period(ClaimPeriodRequest {
            source_selection: None,
            run_id: run_id.to_owned(),
            job_id: job_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            task_kind: FormalTaskKind::DailyEvent,
            period_key: period_key.to_owned(),
            trigger_kind: trigger_kind.to_owned(),
            timezone_name: "UTC".to_owned(),
            window_start_unix_ms: now_unix_ms - 86_400_000,
            window_end_exclusive_unix_ms: now_unix_ms,
            graph_id: "offline-repair-test".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id":"test", "model_id":"test", "generation":1}),
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms,
        })
        .expect("offline_repair_settlement::claim_daily_with_trigger: expected the operation to succeed")
        .run
}

fn workspace_rows_json(
    client: &mut postgres::Client,
    table: &str,
    workspace_id: &str,
) -> serde_json::Value {
    client
        .query_one(
            &format!(
                "SELECT COALESCE(
                    jsonb_agg(to_jsonb(row) ORDER BY to_jsonb(row)::text),
                    '[]'::jsonb)
                 FROM yichen_xingshi.{table} AS row
                 WHERE workspace_id = $1"
            ),
            &[&workspace_id],
        )
        .expect("offline_repair_settlement::workspace_rows_json: expected the operation to succeed")
        .get(0)
}

fn queue_row_json(client: &mut postgres::Client, job_id: &str) -> serde_json::Value {
    client
        .query_one(
            "SELECT jsonb_build_object(
                'job_id', job_id, 'workspace_id', workspace_id, 'state', state,
                'record_json', record_json, 'revision', revision,
                'updated_at_unix_ms', updated_at_unix_ms, 'lease_owner', lease_owner,
                'lease_expires_at_unix_ms', lease_expires_at_unix_ms)
             FROM yichen_jobs.queue WHERE job_id = $1",
            &[&job_id],
        )
        .expect("offline_repair_settlement::queue_row_json: expected the operation to succeed")
        .get(0)
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn offline_repair_settlement_is_atomic_and_does_not_requeue() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .as_millis() as u64;
    let organizer_ready_at = now + 15 * 60 * 1_000 + 1;
    let repair_at = organizer_ready_at + 10;
    let root = std::env::temp_dir().join(format!(
        "yichen-offline-repair-settlement-{}-{now}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let root = root.canonicalize().expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .initialize(&credential)
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    manager.start().expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let catalog = manager.database_catalog().expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let key = WorkspaceDatabaseKey::new("9".repeat(32)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    catalog
        .apply_migrations(&target, &xingshi_formal_migration_set().expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"))
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    catalog
        .apply_migrations(&target, &job_migration_set().expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"))
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"));
    let queue = PostgresJobQueue::new(catalog.connect(&target).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"));
    let mut inspect = catalog.connect(&target).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let workspace = "workspace-offline-repair";
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: workspace.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");

    let leased = claim_daily(
        &store,
        workspace,
        "run-offline-leased",
        "job-offline-leased",
        "2026-09-12",
        now,
    );
    enqueue_formal_job(
        &queue,
        &leased,
        TraceContext::root("a".repeat(32), "b".repeat(16)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        "person-offline-repair",
        now,
    )
    .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    queue
        .claim(
            "worker-offline-repair",
            organizer_ready_at,
            &JobQueueLimits {
                max_concurrent: 2,
                lease_duration_ms: 60_000,
            },
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    store
        .ensure_organizer_plan(EnsureOrganizerPlanRequest {
            plan_id: "plan-offline-leased".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: OrganizerTaskKind::DailyEvent,
            period_key: leased.period_key.clone(),
            cutoff_end_unix_ms: leased.window_end_exclusive_unix_ms,
            due_at_unix_ms: leased.window_end_exclusive_unix_ms,
            now_unix_ms: now,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let organizer_claim = store
        .claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
            workspace_id: workspace.to_owned(),
            worker_id: "organizer-offline-repair".to_owned(),
            lease_id: "organizer-lease-offline-repair".to_owned(),
            lease_duration_ms: 60_000,
            now_unix_ms: organizer_ready_at,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .plan
        .expect("leased organizer plan");
    assert_eq!(organizer_claim.plan_id, "plan-offline-leased");
    store
        .bind_organizer_plan_run(BindOrganizerPlanRunRequest {
            plan_id: organizer_claim.plan_id,
            workspace_id: workspace.to_owned(),
            worker_id: "organizer-offline-repair".to_owned(),
            lease_id: "organizer-lease-offline-repair".to_owned(),
            run_id: leased.run_id.clone(),
            bound_at_unix_ms: organizer_ready_at,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let failed_run = claim_daily(
        &store,
        workspace,
        "run-offline-failed",
        "job-offline-failed",
        "2026-09-11",
        now,
    );
    let failed_trace = TraceContext::root("c".repeat(32), "d".repeat(16)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    enqueue_formal_job(
        &queue,
        &failed_run,
        failed_trace.clone(),
        "person-offline-repair",
        now,
    )
    .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    queue
        .claim(
            "worker-offline-failed",
            organizer_ready_at,
            &JobQueueLimits {
                max_concurrent: 2,
                lease_duration_ms: 60_000,
            },
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let failed_job = queue
        .fail_step(
            &failed_run.job_id,
            "worker-offline-failed",
            organizer_ready_at + 1,
            ErrorEnvelope::new(
                "xingshi.formal.offline_test_failure",
                ErrorCategory::Conflict,
                "error.xingshi.formal.offline_test_failure",
                Retryability::Manual,
                ErrorSeverity::Warning,
                failed_trace.trace_id,
            )
            .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
            None,
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let no_job = claim_daily(
        &store,
        workspace,
        "run-offline-no-job",
        "job-offline-no-job",
        "2026-09-13",
        now + 2,
    );
    let queued = claim_daily(
        &store,
        workspace,
        "run-offline-queued",
        "job-offline-queued",
        "2026-09-10",
        now + 2,
    );
    enqueue_formal_job(
        &queue,
        &queued,
        TraceContext::root("1".repeat(32), "2".repeat(16)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        "person-offline-repair",
        now + 2,
    )
    .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let manual = claim_daily_with_trigger(
        &store,
        workspace,
        "run-offline-manual",
        "job-offline-manual",
        "2026-09-09",
        "manual",
        now,
    );
    enqueue_formal_job(
        &queue,
        &manual,
        TraceContext::root("1".repeat(32), "2".repeat(16)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        "person-offline-repair",
        now,
    )
    .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    for (run, plan_id) in [
        (&queued, "plan-offline-queued"),
        (&manual, "plan-offline-manual"),
        (&failed_run, "plan-offline-failed"),
        (&no_job, "plan-offline-no-job"),
    ] {
        store
            .ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: plan_id.to_owned(),
                workspace_id: workspace.to_owned(),
                task_kind: OrganizerTaskKind::DailyEvent,
                period_key: run.period_key.clone(),
                cutoff_end_unix_ms: run.window_end_exclusive_unix_ms,
                due_at_unix_ms: run.window_end_exclusive_unix_ms,
                now_unix_ms: now,
            })
            .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    }

    store
        .ensure_organizer_plan(EnsureOrganizerPlanRequest {
            plan_id: "plan-protected-completed".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: OrganizerTaskKind::DailyEvent,
            period_key: "2026-09-01".to_owned(),
            cutoff_end_unix_ms: now - 10,
            due_at_unix_ms: now - 10,
            now_unix_ms: now,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    inspect
        .execute(
            "UPDATE yichen_xingshi.organizer_plans
             SET status='completed', updated_at_unix_ms=$2
             WHERE plan_id=$1",
            &[&"plan-protected-completed", &(now as i64)],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.organizer_receipts
                (receipt_id, plan_id, workspace_id, claim_lease_id, task_kind,
                 period_key, status, result_json, result_sha256, completed_at_unix_ms)
             VALUES ($1, $2, $3, $4, 'daily_event', '2026-09-01', 'completed',
                     $5, $6, $7)",
            &[
                &"receipt-protected-completed",
                &"plan-protected-completed",
                &workspace,
                &"lease-protected-completed",
                &json!({"preserve": ["full", "json"]}),
                &"7".repeat(64),
                &(now as i64),
            ],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_memory_m01_watermarks
                (workspace_id, highest_contiguous_origin_m01_seq, updated_at_unix_ms)
             VALUES ($1, 41, $2)",
            &[&workspace, &(now as i64)],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.cognition_records
                (workspace_id, cognition_id, content, notes, score, tags_json,
                 revision, created_at_unix_ms, updated_at_unix_ms, source_refs_json,
                 classification_basis, short_summary, domain, action_hint)
             VALUES ($1, 'cognition-protected', 'preserved formal cognition', NULL,
                     90, '[\"protected\"]'::jsonb, 1, $2, $2,
                     '[{\"kind\":\"fixture\",\"id\":\"protected\"}]'::jsonb,
                     'fixture basis', 'fixture summary', 'fixture', NULL)",
            &[&workspace, &(now as i64)],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");

    let other_workspace = "workspace-offline-repair-isolated";
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: other_workspace.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let isolated_run = claim_daily(
        &store,
        other_workspace,
        "run-isolated-valid",
        "job-isolated-valid",
        "2026-09-12",
        now,
    );
    enqueue_formal_job(
        &queue,
        &isolated_run,
        TraceContext::root("3".repeat(32), "4".repeat(16)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        "person-isolated",
        now,
    )
    .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let isolated_job_before = queue.get(&isolated_run.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let protected_receipt_before: serde_json::Value = inspect
        .query_one(
            "SELECT to_jsonb(receipt) FROM yichen_xingshi.organizer_receipts AS receipt
             WHERE receipt_id='receipt-protected-completed'",
            &[],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .get(0);
    let protected_before = [
        workspace_rows_json(&mut inspect, "formal_memory_m01_watermarks", workspace),
        workspace_rows_json(&mut inspect, "formal_period_heads", workspace),
        workspace_rows_json(&mut inspect, "cognition_records", workspace),
    ];

    let settlement = store
        .settle_unfinished_formal_jobs_after_offline_repair(OfflineRepairFormalSettlementRequest {
            workspace_id: workspace.to_owned(),
            requested_by: "person-offline-repair".to_owned(),
            settled_at_unix_ms: repair_at,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    assert_eq!(settlement.cancelled_job_count, 3);
    assert_eq!(settlement.cancelled_formal_run_count, 4);
    assert_eq!(settlement.cancelled_organizer_run_count, 4);
    assert_eq!(settlement.cancelled.len(), 3);
    assert_eq!(settlement.cancelled_runs_without_jobs.len(), 1);
    assert_eq!(
        queue.get(&leased.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").state,
        JobState::Cancelled
    );
    assert_eq!(
        queue.get(&queued.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").state,
        JobState::Cancelled
    );
    assert_eq!(
        queue.get(&manual.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").state,
        JobState::Cancelled
    );
    assert_eq!(
        store.get_run(&leased.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").status,
        FormalRunStatus::Cancelled
    );
    assert_eq!(
        store.get_run(&no_job.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").status,
        FormalRunStatus::Cancelled
    );
    assert_eq!(queue.get(&failed_run.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"), failed_job);
    let reconciled_failed_run = store.get_run(&failed_run.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    assert_eq!(reconciled_failed_run.status, FormalRunStatus::Failed);
    assert_eq!(
        reconciled_failed_run.error_code.as_deref(),
        Some("xingshi.formal.offline_test_failure")
    );
    let failed_plans: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.organizer_plans
             WHERE workspace_id=$1 AND status='failed'",
            &[&workspace],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .get(0);
    assert_eq!(failed_plans, 5);
    assert_eq!(
        queue.get(&isolated_run.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        isolated_job_before
    );
    assert_eq!(
        store.get_run(&isolated_run.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        isolated_run
    );
    let protected_after = [
        workspace_rows_json(&mut inspect, "formal_memory_m01_watermarks", workspace),
        workspace_rows_json(&mut inspect, "formal_period_heads", workspace),
        workspace_rows_json(&mut inspect, "cognition_records", workspace),
    ];
    assert_eq!(protected_after, protected_before);
    let protected_receipt_after: serde_json::Value = inspect
        .query_one(
            "SELECT to_jsonb(receipt) FROM yichen_xingshi.organizer_receipts AS receipt
             WHERE receipt_id='receipt-protected-completed'",
            &[],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .get(0);
    assert_eq!(protected_receipt_after, protected_receipt_before);
    let settled_bound_again = store
        .settle_formal_organizer_plan(SettleFormalOrganizerPlanRequest {
            workspace_id: workspace.to_owned(),
            run_id: leased.run_id.clone(),
            status: FormalRunStatus::Cancelled,
            error_code: OFFLINE_REPAIR_FORMAL_CANCELLATION_REASON.to_owned(),
            settled_at_unix_ms: repair_at + 1,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
        .expect("bound organizer settlement remains idempotent after repair");
    assert_eq!(settled_bound_again.status, OrganizerPlanStatus::Failed);
    assert!(
        queue
            .recover_expired(repair_at + 120_000)
            .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
            .inspected
            == 0
    );

    let second = store
        .settle_unfinished_formal_jobs_after_offline_repair(OfflineRepairFormalSettlementRequest {
            workspace_id: workspace.to_owned(),
            requested_by: "person-offline-repair".to_owned(),
            settled_at_unix_ms: repair_at + 2,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    assert_eq!(second.cancelled_job_count, 0);
    assert_eq!(second.cancelled_formal_run_count, 0);
    assert_eq!(second.cancelled_organizer_run_count, 0);

    let rollback_workspace = "workspace-offline-repair-rollback";
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: rollback_workspace.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let rollback_good = claim_daily(
        &store,
        rollback_workspace,
        "run-rollback-a-good",
        "job-rollback-a-good",
        "2026-09-10",
        now,
    );
    let rollback_bad = claim_daily(
        &store,
        rollback_workspace,
        "run-rollback-z-bad",
        "job-rollback-z-bad",
        "2026-09-11",
        now,
    );
    for (index, run) in [&rollback_good, &rollback_bad].into_iter().enumerate() {
        enqueue_formal_job(
            &queue,
            run,
            TraceContext::root(
                (if index == 0 { "5" } else { "6" }).repeat(32),
                (if index == 0 { "7" } else { "8" }).repeat(16),
            )
            .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
            "person-offline-rollback",
            now,
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    }
    let rollback_good_job = queue.get(&rollback_good.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let rollback_bad_job = queue.get(&rollback_bad.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let rollback_good_run = store.get_run(&rollback_good.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let rollback_bad_run = store.get_run(&rollback_bad.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");

    inspect
        .execute(
            "UPDATE yichen_jobs.queue SET state='running' WHERE job_id=$1",
            &[&rollback_bad.job_id],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let scalar_mismatch_before = queue_row_json(&mut inspect, &rollback_bad.job_id);
    assert!(
        store
            .settle_unfinished_formal_jobs_after_offline_repair(
                OfflineRepairFormalSettlementRequest {
                    workspace_id: rollback_workspace.to_owned(),
                    requested_by: "person-offline-rollback".to_owned(),
                    settled_at_unix_ms: repair_at + 10,
                },
            )
            .is_err(),
        "a SQL/JSON state mismatch must roll back earlier cancellations"
    );
    assert_eq!(
        queue.get(&rollback_good.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        rollback_good_job
    );
    assert_eq!(
        store.get_run(&rollback_good.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        rollback_good_run
    );
    assert_eq!(
        queue_row_json(&mut inspect, &rollback_bad.job_id),
        scalar_mismatch_before
    );
    assert_eq!(
        store.get_run(&rollback_bad.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        rollback_bad_run
    );

    inspect
        .execute(
            "UPDATE yichen_jobs.queue SET state='queued', record_json='{}'::jsonb
             WHERE job_id=$1",
            &[&rollback_bad.job_id],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let malformed_before = queue_row_json(&mut inspect, &rollback_bad.job_id);
    assert!(
        store
            .settle_unfinished_formal_jobs_after_offline_repair(
                OfflineRepairFormalSettlementRequest {
                    workspace_id: rollback_workspace.to_owned(),
                    requested_by: "person-offline-rollback".to_owned(),
                    settled_at_unix_ms: repair_at + 11,
                },
            )
            .is_err(),
        "a malformed JobRecord must roll back earlier cancellations"
    );
    assert_eq!(
        queue.get(&rollback_good.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        rollback_good_job
    );
    assert_eq!(
        store.get_run(&rollback_good.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        rollback_good_run
    );
    assert_eq!(
        queue_row_json(&mut inspect, &rollback_bad.job_id),
        malformed_before
    );
    assert_eq!(
        store.get_run(&rollback_bad.run_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        rollback_bad_run
    );
    inspect
        .execute(
            "UPDATE yichen_jobs.queue SET record_json=$2 WHERE job_id=$1",
            &[
                &rollback_bad.job_id,
                &serde_json::to_value(&rollback_bad_job).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
            ],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");

    let inconsistent_run = claim_daily(
        &store,
        workspace,
        "run-offline-inconsistent-success",
        "job-offline-inconsistent-success",
        "2026-09-14",
        now + 5,
    );
    enqueue_formal_job(
        &queue,
        &inconsistent_run,
        TraceContext::root("e".repeat(32), "f".repeat(16)).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        "person-offline-repair",
        now + 5,
    )
    .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    let mut inconsistent_job = queue.get(&inconsistent_run.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    inconsistent_job.state = JobState::Succeeded;
    for step in &mut inconsistent_job.steps {
        step.state = yichen_contracts::JobStepState::Succeeded;
        step.finished_at_unix_ms = Some(now + 6);
    }
    inconsistent_job.updated_at_unix_ms = now + 6;
    inconsistent_job
        .validate()
        .expect("synthetic succeeded queue record");
    inspect
        .execute(
            "UPDATE yichen_jobs.queue SET state='succeeded', record_json=$2,
             updated_at_unix_ms=$3 WHERE job_id=$1",
            &[
                &inconsistent_job.job_id,
                &serde_json::to_value(&inconsistent_job).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
                &(inconsistent_job.updated_at_unix_ms as i64),
            ],
        )
        .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    assert!(
        store
            .settle_unfinished_formal_jobs_after_offline_repair(
                OfflineRepairFormalSettlementRequest {
                    workspace_id: workspace.to_owned(),
                    requested_by: "person-offline-repair".to_owned(),
                    settled_at_unix_ms: repair_at + 20,
                },
            )
            .is_err(),
        "queue success without a formal receipt must fail closed"
    );
    assert_eq!(
        store
            .get_run(&inconsistent_run.run_id)
            .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
            .expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed")
            .status,
        FormalRunStatus::Pending
    );
    assert_eq!(
        queue.get(&inconsistent_run.job_id).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed").expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed"),
        inconsistent_job
    );

    drop(inspect);
    drop(queue);
    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
    std::fs::remove_dir_all(&root).expect("offline_repair_settlement::offline_repair_settlement_is_atomic_and_does_not_requeue: expected the operation to succeed");
}
