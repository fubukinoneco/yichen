//! Opt-in queue and source-boundary checks against an isolated PostgreSQL cluster.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{NaiveDate, TimeZone, Utc};
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BindOrganizerPlanRunRequest, ClaimNextOrganizerPlanRequest, ClaimPeriodRequest,
    CompleteOrganizerPlanRequest, EnsureOrganizerPlanRequest, FailOrganizerPlanRequest,
    FormalRunStatus, FormalRunSupersessionKind, FormalTaskKind, HostBusinessBundleFreezeRequest,
    OrganizerClaimDisposition, OrganizerPlanStatus, OrganizerTaskKind,
    PostgresHostBusinessBundleService, PostgresXingshiFormalStore,
    RecoverFailedOrganizerPlanRequest, SettleFormalOrganizerPlanRequest,
    UpsertFormalSettingsRequest, XINGSHI_FORMAL_BINDING_PROFILE_ID,
    host_business_source_coverage_sha256, validate_host_business_bundle,
    xingshi_formal_migration_set,
};

fn midnight(date: &str) -> u64 {
    Utc.from_utc_datetime(
        &NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .expect("organizer_calendar_acceptance::midnight: expected the operation to succeed")
            .and_hms_opt(0, 0, 0)
            .expect("organizer_calendar_acceptance::midnight: expected the operation to succeed"),
    )
    .timestamp_millis() as u64
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated PostgreSQL cluster"]
fn due_kind_order_and_monthly_completed_source_boundaries() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
        .as_millis();
    let root = std::env::temp_dir().join(format!(
        "yichen-organizer-calendar-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).expect("new isolated temporary test root should be created");
    let root = root.canonicalize().expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
        .initialize(&credential)
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    manager.start().expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let catalog = manager.database_catalog().expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let key = WorkspaceDatabaseKey::new("8".repeat(32)).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    catalog
        .apply_migrations(&target, &xingshi_formal_migration_set().expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"))
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    catalog
        .apply_migrations(&target, &yichen_jobs::job_migration_set().expect("jobs migration set"))
        .expect("manual admission requires the real framework queue schema");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"));
    let mut inspect = catalog.connect(&target).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let workspace = "workspace-calendar";
    let now = midnight("2026-09-08") + 3_600_000;
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: workspace.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    store.acquire_organizer_write_lease(yichen_xingshi_runtime::OrganizerWriteLeaseRequest {
        workspace_id: workspace.to_owned(), lease_id: "calendar-first-memory".to_owned(),
        holder_id: "calendar-fixture".to_owned(), scope: yichen_xingshi_runtime::OrganizerWriteScope::FormalMemory,
        lease_duration_ms: 30_000, now_unix_ms: now,
    }).unwrap().unwrap();
    store.ingest_formal_memory_page(yichen_xingshi_runtime::FormalMemoryM01PageRequest {
        workspace_id: workspace.to_owned(), write_lease_id: "calendar-first-memory".to_owned(),
        source_cursor: 0, next_source_cursor: 1, source_high_watermark: 1, ingested_at_unix_ms: now,
        entries: vec![yichen_xingshi_runtime::FormalMemoryM01PageEntry {
            origin_m01_seq: 1, information_id: "calendar-first-information".to_owned(),
            final_hash: "f".repeat(64), journal_content_hash: "b".repeat(64),
            inline_snapshot: json!({
                "schema_name":"beichen.final_standard_information","schema_version":"1.0",
                "information_id":"calendar-first-information","final_hash":"f".repeat(64),
                "category":"human_message","direction":"inbound","received_at":"2025-01-01T00:00:00Z","experience_order":1,
                "path":{"ingress_domain":"external_channel","stable_endpoint":"qq:room","activity_scope":"room"},
                "actor":{"kind":"human","channel_account_id":"calendar-user"},
                "target":{"kind":"direct_session","target_id":"target","thread_id":"thread"},
                "audience":{"visibility":"direct","channel_account_ids":["calendar-user"]},
                "content":[{"kind":"text","part_id":"p1","text":"Calendar origin"}],"relations":[],"runtime":{"run_id":"calendar-fixture"},
                "identity":{"status":"resolved","revision":"v1","evidence":[{"provider":"test","evidence_id":"identity"}],"canonical_subject_id":"calendar-user"},
                "governance":{"status":"resolved","revision":"v1","evidence":[{"provider":"test","evidence_id":"governance"}],"administrative_identity":false},
                "completeness":{"status":"complete","reasons":[]},
                "source_proof":{"adapter":"qq","connector_id":"qq","protocol":"qq","normalization_version":"legacy-inbound-event-v1","external_message_id":"calendar-message"},
                "raw_evidence":{"status":"durable","sha256":"c".repeat(64),"reference":"evidence"},"source_revision":"test-v1"
            }),
        }],
    }).expect("calendar fixtures have an actual committed first memory");
    store.release_organizer_write_lease(yichen_xingshi_runtime::ReleaseOrganizerWriteLeaseRequest {
        workspace_id: workspace.to_owned(), lease_id: "calendar-first-memory".to_owned(), holder_id: "calendar-fixture".to_owned(),
        released_at_unix_ms: now + 1,
    }).unwrap();
    let plan = |id: &str, kind, period: &str, cutoff: &str, due| {
        store
            .ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: id.to_owned(),
                workspace_id: workspace.to_owned(),
                task_kind: kind,
                period_key: period.to_owned(),
                cutoff_end_unix_ms: midnight(cutoff),
                due_at_unix_ms: due,
                now_unix_ms: now,
            })
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
    };
    let claim = |lease: &str| {
        store
            .claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
                workspace_id: workspace.to_owned(),
                worker_id: "calendar-worker".to_owned(),
                lease_id: lease.to_owned(),
                lease_duration_ms: 60_000,
                now_unix_ms: now,
            })
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
    };
    plan(
        "month-aug",
        OrganizerTaskKind::Monthly,
        "2026-08",
        "2026-09-01",
        midnight("2026-09-01") + 1_200_000,
    );
    for _ in 0..2 {
        let peek = store.peek_next_organizer_plan(workspace, now).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
        let pending = peek.plan.expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
        assert_eq!(pending.plan_id, "month-aug");
        assert_eq!(pending.status, OrganizerPlanStatus::Pending);
        assert!(pending.lease_id.is_none());
    }
    let first = claim("month-failed-lease");
    assert_eq!(first.plan.expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").plan_id, "month-aug");
    let failed_month = store
        .fail_organizer_plan(FailOrganizerPlanRequest {
            plan_id: "month-aug".to_owned(),
            workspace_id: workspace.to_owned(),
            worker_id: "calendar-worker".to_owned(),
            lease_id: "month-failed-lease".to_owned(),
            receipt_id: "month-failed-receipt".to_owned(),
            error_code: "test.month_failed".to_owned(),
            failed_at_unix_ms: now,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    assert_eq!(
        claim("failed-plan-is-terminal").disposition,
        OrganizerClaimDisposition::NoEligiblePlan,
        "a failed plan is only reopened by explicit recovery"
    );
    let recovered_month = store
        .recover_failed_organizer_plan(RecoverFailedOrganizerPlanRequest {
            plan_id: failed_month.plan_id.clone(),
            workspace_id: workspace.to_owned(),
            expected_error_code: failed_month.error_code.clone().expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"),
            expected_updated_at_unix_ms: failed_month.updated_at_unix_ms,
            recovered_at_unix_ms: failed_month.updated_at_unix_ms + 1,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    assert_eq!(recovered_month.plan.status, OrganizerPlanStatus::Pending);
    assert_eq!(inspect.query_one(
        "SELECT count(*) FROM yichen_xingshi.organizer_period_progress WHERE workspace_id=$1",
        &[&workspace],
    ).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").get::<_, i64>(0), 0, "failure does not advance progress");

    for (id, kind, period, cutoff) in [
        ("year-old", OrganizerTaskKind::Yearly, "2025", "2026-01-01"),
        (
            "month-jul",
            OrganizerTaskKind::Monthly,
            "2026-07",
            "2026-08-01",
        ),
        (
            "week-later",
            OrganizerTaskKind::Weekly,
            "2026-W36",
            "2026-09-07",
        ),
        (
            "week-earlier",
            OrganizerTaskKind::Weekly,
            "2026-W35",
            "2026-08-31",
        ),
        (
            "daily-later",
            OrganizerTaskKind::DailyEvent,
            "2026-09-07",
            "2026-09-08",
        ),
        (
            "backup-due",
            OrganizerTaskKind::MonthlyBackup,
            "2026-06",
            "2026-07-01",
        ),
    ] {
        plan(id, kind, period, cutoff, midnight(cutoff)
            + if kind == OrganizerTaskKind::Yearly { 30 * 60_000 } else { 0 });
    }
    plan(
        "week-future",
        OrganizerTaskKind::Weekly,
        "2026-W38",
        "2026-09-21",
        midnight("2026-09-21"),
    );
    let annual_alias = store.ensure_organizer_plan(EnsureOrganizerPlanRequest {
        plan_id: "year-current-alias".to_owned(), workspace_id: workspace.to_owned(),
        task_kind: OrganizerTaskKind::Yearly, period_key: "2026".to_owned(),
        cutoff_end_unix_ms: midnight("2026-01-01"), due_at_unix_ms: midnight("2026-01-01") + 30 * 60_000,
        now_unix_ms: now,
    }).expect("annual plan reuses the legacy source cutoff");
    assert_eq!(annual_alias.plan_id, "year-old");
    assert_eq!(annual_alias.period_key, "2025");
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.organizer_plans WHERE workspace_id=$1 AND task_kind='yearly'",
        &[&workspace]).unwrap().get::<_, i64>(0), 1);
    plan(
        "backup-future",
        OrganizerTaskKind::MonthlyBackup,
        "2026-07",
        "2026-08-01",
        now + 86_400_000,
    );
    assert_eq!(
        store
            .latest_organizer_plan_for_reconciliation(workspace)
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .plan_id,
        "daily-later",
        "weekly and monthly plans have independent missing-period reconciliation"
    );
    for (index, expected) in [
        "daily-later",
        "week-earlier",
        "week-later",
        "month-jul",
        "month-aug",
        "year-old",
        "backup-due",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            store
                .peek_next_organizer_plan(workspace, now)
                .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
                .plan
                .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
                .plan_id,
            *expected
        );
        let lease = format!("calendar-lease-{index}");
        let claimed = claim(&lease);
        assert_eq!(claimed.disposition, OrganizerClaimDisposition::Claimed);
        assert_eq!(claimed.plan.expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").plan_id, *expected);
        assert_ne!(
            claim("duplicate-worker-lease").disposition,
            OrganizerClaimDisposition::Claimed
        );
        let result = json!({"empty":true});
        let completion = CompleteOrganizerPlanRequest {
            plan_id: (*expected).to_owned(),
            workspace_id: workspace.to_owned(),
            worker_id: "calendar-worker".to_owned(),
            lease_id: lease,
            status: OrganizerPlanStatus::CompletedNoop,
            receipt_id: format!("calendar-receipt-{index}"),
            result_sha256: format!("{:x}", Sha256::digest(serde_json::to_vec(&result).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"))),
            result,
            completed_at_unix_ms: now,
        };
        store.complete_organizer_plan(completion.clone()).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
        store.complete_organizer_plan(completion).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    }
    assert_eq!(
        store
            .peek_next_organizer_plan(workspace, now)
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .disposition,
        OrganizerClaimDisposition::NoEligiblePlan
    );
    assert_eq!(
        claim("future-not-due").disposition,
        OrganizerClaimDisposition::NoEligiblePlan
    );
    assert_eq!(inspect.query_one(
        "SELECT count(*) FROM yichen_xingshi.organizer_period_progress WHERE workspace_id=$1",
        &[&workspace],
    ).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").get::<_, i64>(0), 7);
    assert_eq!(
        inspect
            .query_one("SELECT count(*) FROM yichen_xingshi.formal_runs", &[])
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .get::<_, i64>(0),
        0,
        "peek and organizer claims do not duplicate formal jobs"
    );

    let formal_run = |id: &str, kind, period: &str, start: &str, end: &str| {
        store
            .claim_period(ClaimPeriodRequest {
                source_selection: None,
                run_id: id.to_owned(),
                job_id: format!("job-{id}"),
                workspace_id: workspace.to_owned(),
                task_kind: kind,
                period_key: period.to_owned(),
                // Month fixtures freeze several independent queued periods;
                // they do not simulate concurrent ordinary manual admission.
                trigger_kind: if kind == FormalTaskKind::MonthlyJournal { "scheduled" } else { "manual" }.to_owned(),
                timezone_name: "UTC".to_owned(),
                window_start_unix_ms: midnight(start),
                window_end_exclusive_unix_ms: midnight(end),
                graph_id: "calendar-graph".to_owned(),
                graph_hash: "a".repeat(64),
                binding_version: 1,
                prompt_bundle_hash: "b".repeat(64),
                output_contract_version: 1,
                route: json!({"channel_id":"test","model_id":"test","generation":1}),
                supersession_kind: None,
                supersedes_run_id: None,
                source_fingerprint_sha256: None,
                now_unix_ms: now,
            })
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .run
    };

    plan(
        "daily-terminal-failure",
        OrganizerTaskKind::DailyEvent,
        "2026-09-06",
        "2026-09-07",
        midnight("2026-09-07"),
    );
    let terminal_claim = claim("terminal-failure-lease");
    assert_eq!(
        terminal_claim.plan.expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").plan_id,
        "daily-terminal-failure"
    );
    let terminal_run = formal_run(
        "run-terminal-failure",
        FormalTaskKind::DailyEvent,
        "2026-09-06",
        "2026-09-06",
        "2026-09-07",
    );
    store
        .bind_organizer_plan_run(BindOrganizerPlanRunRequest {
            plan_id: "daily-terminal-failure".to_owned(),
            workspace_id: workspace.to_owned(),
            worker_id: "calendar-worker".to_owned(),
            lease_id: "terminal-failure-lease".to_owned(),
            run_id: terminal_run.run_id.clone(),
            bound_at_unix_ms: now,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    inspect
        .execute(
            "UPDATE yichen_xingshi.formal_runs
             SET status='failed', error_code='test.formal_failed'
             WHERE run_id=$1",
            &[&terminal_run.run_id],
        )
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    let settlement = SettleFormalOrganizerPlanRequest {
        workspace_id: workspace.to_owned(),
        run_id: terminal_run.run_id.clone(),
        status: FormalRunStatus::Failed,
        error_code: "test.formal_failed".to_owned(),
        settled_at_unix_ms: now,
    };
    let settled = store
        .settle_formal_organizer_plan(settlement.clone())
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
        .expect("bound plan");
    assert_eq!(settled.status, OrganizerPlanStatus::Failed);
    assert!(settled.claimed_by.is_none());
    assert!(settled.lease_id.is_none());
    assert_eq!(
        store
            .settle_formal_organizer_plan(settlement)
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .expect("idempotent bound plan")
            .status,
        OrganizerPlanStatus::Failed
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_period_progress
                 WHERE workspace_id=$1",
                &[&workspace],
            )
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .get::<_, i64>(0),
        7,
        "terminal failure settlement does not advance progress"
    );

    assert_eq!(
        claim("terminal-failure-is-not-automatic-retry").disposition,
        OrganizerClaimDisposition::NoEligiblePlan
    );
    let recovered_terminal = store
        .recover_failed_organizer_plan(RecoverFailedOrganizerPlanRequest {
            plan_id: settled.plan_id.clone(),
            workspace_id: workspace.to_owned(),
            expected_error_code: settled.error_code.clone().expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"),
            expected_updated_at_unix_ms: settled.updated_at_unix_ms,
            recovered_at_unix_ms: settled.updated_at_unix_ms + 1,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    assert_eq!(recovered_terminal.plan.status, OrganizerPlanStatus::Pending);
    let retry_claim = store
        .claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
            workspace_id: workspace.to_owned(),
            worker_id: "calendar-worker".to_owned(),
            lease_id: "terminal-recovery-lease".to_owned(),
            lease_duration_ms: 60_000,
            now_unix_ms: now + 2,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    assert_eq!(retry_claim.plan.expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").plan_id, "daily-terminal-failure");
    let retry_run = store
        .claim_period(ClaimPeriodRequest {
            source_selection: None,
            run_id: "run-terminal-recovery".to_owned(),
            job_id: "job-run-terminal-recovery".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: FormalTaskKind::DailyEvent,
            period_key: "2026-09-06".to_owned(),
            trigger_kind: "scheduled".to_owned(),
            timezone_name: "UTC".to_owned(),
            window_start_unix_ms: midnight("2026-09-06"),
            window_end_exclusive_unix_ms: midnight("2026-09-07"),
            graph_id: "calendar-graph".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id":"test","model_id":"test","generation":2}),
            supersession_kind: Some(FormalRunSupersessionKind::ManualRerun),
            supersedes_run_id: Some(terminal_run.run_id.clone()),
            source_fingerprint_sha256: None,
            now_unix_ms: now + 2,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
        .run;
    store
        .bind_organizer_plan_run(BindOrganizerPlanRunRequest {
            plan_id: "daily-terminal-failure".to_owned(),
            workspace_id: workspace.to_owned(),
            worker_id: "calendar-worker".to_owned(),
            lease_id: "terminal-recovery-lease".to_owned(),
            run_id: retry_run.run_id.clone(),
            bound_at_unix_ms: now + 2,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_plan_run_bindings
                 WHERE workspace_id=$1 AND plan_id='daily-terminal-failure'",
                &[&workspace],
            )
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .get::<_, i64>(0),
        2,
        "recovery preserves the failed binding and adds the new lease binding"
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_receipts
                 WHERE workspace_id=$1 AND plan_id='daily-terminal-failure'",
                &[&workspace],
            )
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .get::<_, i64>(0),
        1,
        "the first failed receipt remains durable while the retry is in flight"
    );
    inspect
        .execute(
            "UPDATE yichen_xingshi.formal_runs
             SET status='failed', error_code='test.recovery_failed'
             WHERE run_id=$1",
            &[&retry_run.run_id],
        )
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    store
        .settle_formal_organizer_plan(SettleFormalOrganizerPlanRequest {
            workspace_id: workspace.to_owned(),
            run_id: retry_run.run_id,
            status: FormalRunStatus::Failed,
            error_code: "test.recovery_failed".to_owned(),
            settled_at_unix_ms: now + 3,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_receipts
                 WHERE workspace_id=$1 AND plan_id='daily-terminal-failure'",
                &[&workspace],
            )
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
            .get::<_, i64>(0),
        2,
        "each failed lease retains its own immutable receipt"
    );

    plan(
        "daily-after-terminal-failure",
        OrganizerTaskKind::DailyEvent,
        "2026-09-05",
        "2026-09-06",
        midnight("2026-09-06"),
    );
    let after_terminal = claim("after-terminal-failure-lease");
    assert_eq!(
        after_terminal.plan.expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed").plan_id,
        "daily-after-terminal-failure",
        "a terminal formal failure must not hold the organizer lane"
    );
    store
        .fail_organizer_plan(FailOrganizerPlanRequest {
            plan_id: "daily-after-terminal-failure".to_owned(),
            workspace_id: workspace.to_owned(),
            worker_id: "calendar-worker".to_owned(),
            lease_id: "after-terminal-failure-lease".to_owned(),
            receipt_id: "after-terminal-failure-receipt".to_owned(),
            error_code: "test.cleanup".to_owned(),
            failed_at_unix_ms: now,
        })
        .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");

    for (period, start, end) in [
        ("2026-W31", "2026-07-27", "2026-08-03"),
        ("2026-W35", "2026-08-24", "2026-08-31"),
        ("2026-W36", "2026-08-31", "2026-09-07"),
        ("2025-W35", "2025-08-25", "2025-09-01"),
        ("2025-W36", "2025-09-01", "2025-09-08"),
        ("2025-W52", "2025-12-22", "2025-12-29"),
        ("2026-W01", "2025-12-29", "2026-01-05"),
    ] {
        let run = formal_run(
            &format!("source-{period}"),
            FormalTaskKind::WeeklyJournal,
            period,
            start,
            end,
        );
        inspect
            .execute(
                "UPDATE yichen_xingshi.formal_runs SET status='completed_noop' WHERE run_id=$1",
                &[&run.run_id],
            )
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
        inspect.execute(
            "INSERT INTO yichen_xingshi.run_receipts(receipt_id,run_id,status,barrier_summary_json,commit_ids_json,result_json,result_sha256,completed_at_unix_ms) VALUES($1,$2,'completed_noop','{}','[]','{}',$3,$4)",
            &[&format!("receipt-{period}"), &run.run_id, &"a".repeat(64), &(now as i64)],
        ).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    }
    let business = PostgresHostBusinessBundleService::new(catalog.connect(&target).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"));
    for (month, start, end, included, excluded) in [
        (
            "2026-08",
            "2026-08-01",
            "2026-09-01",
            vec!["2026-W31", "2026-W35"],
            "2026-W36",
        ),
        (
            "2025-08",
            "2025-08-01",
            "2025-09-01",
            vec!["2025-W35"],
            "2025-W36",
        ),
        (
            "2025-12",
            "2025-12-01",
            "2026-01-01",
            vec!["2025-W52"],
            "2026-W01",
        ),
        (
            "2026-01",
            "2026-01-01",
            "2026-02-01",
            vec!["2026-W01"],
            "2025-W52",
        ),
        ("2026-02", "2026-02-01", "2026-03-01", vec![], "2026-W01"),
    ] {
        let run = formal_run(
            &format!("month-{month}"),
            FormalTaskKind::MonthlyJournal,
            month,
            start,
            end,
        );
        let request = |keys: Vec<String>| {
            HostBusinessBundleFreezeRequest {
            run_id: run.run_id.clone(),
            coverage_sha256: host_business_source_coverage_sha256(
                FormalTaskKind::MonthlyJournal,
                month,
                &keys,
                &[],
                &[],
            )
            .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed"),
            source_period_keys: keys,
            source_weekly_period_keys: vec![],
            source_monthly_period_keys: vec![],
            trigger_run_id: None,
            prior_month_period_key: None,
            formal_memory_source_bundle: None,
        }
        };
        let keys = included
            .iter()
            .map(|key| (*key).to_owned())
            .collect::<Vec<_>>();
        let frozen = business.freeze(request(keys.clone())).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
        validate_host_business_bundle(&frozen).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
        assert_eq!(frozen.source_period_keys, keys);
        assert_eq!(frozen.run_receipts.len(), included.len());
        assert_eq!(
            business
                .freeze(request(keys.clone()))
                .expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed")
                .bundle_sha256,
            frozen.bundle_sha256
        );
        let mut wrong_month = keys;
        wrong_month.push(excluded.to_owned());
        wrong_month.sort();
        assert!(
            business.freeze(request(wrong_month)).is_err(),
            "{month} must reject a week whose covered Sunday is elsewhere"
        );
    }
    let annual_workspace = "calendar-year-binding";
    store.upsert_settings(UpsertFormalSettingsRequest {
        workspace_id: annual_workspace.to_owned(), enabled: true, timezone_name: "UTC".to_owned(),
        binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(), expected_revision: None, now_unix_ms: now,
    }).expect("annual binding settings");
    store.ensure_organizer_plan(EnsureOrganizerPlanRequest {
        plan_id: "annual-legacy-binding-plan".to_owned(), workspace_id: annual_workspace.to_owned(),
        task_kind: OrganizerTaskKind::Yearly, period_key: "2025".to_owned(), cutoff_end_unix_ms: midnight("2026-01-01"),
        due_at_unix_ms: midnight("2026-01-01") + 30 * 60_000, now_unix_ms: now,
    }).expect("legacy annual plan");
    let annual_claim = store.claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
        workspace_id: annual_workspace.to_owned(), worker_id: "calendar-worker".to_owned(),
        lease_id: "annual-bind-lease".to_owned(), lease_duration_ms: 60_000, now_unix_ms: now,
    }).expect("claim actual annual lease");
    assert_eq!(annual_claim.disposition, OrganizerClaimDisposition::Claimed);
    let annual_request = ClaimPeriodRequest {
        source_selection: None, run_id: "annual-current-binding-run".to_owned(), job_id: "annual-current-binding-job".to_owned(),
        workspace_id: annual_workspace.to_owned(), task_kind: FormalTaskKind::YearlyJournal, period_key: "2026".to_owned(),
        trigger_kind: "scheduled".to_owned(), timezone_name: "UTC".to_owned(), window_start_unix_ms: midnight("2025-01-01"),
        window_end_exclusive_unix_ms: midnight("2026-01-01"), graph_id: "calendar-graph".to_owned(),
        graph_hash: "a".repeat(64), binding_version: 1, prompt_bundle_hash: "b".repeat(64), output_contract_version: 1,
        route: json!({"channel_id":"test","model_id":"test","generation":1}), supersession_kind: None,
        supersedes_run_id: None, source_fingerprint_sha256: None, now_unix_ms: now,
    };
    let annual_run = store.claim_period(annual_request.clone()).expect("current annual run").run;
    let binding = BindOrganizerPlanRunRequest {
        plan_id: "annual-legacy-binding-plan".to_owned(), workspace_id: annual_workspace.to_owned(),
        worker_id: "calendar-worker".to_owned(), lease_id: "annual-bind-lease".to_owned(),
        run_id: annual_run.run_id.clone(), bound_at_unix_ms: now,
    };
    store.bind_organizer_plan_run(binding.clone()).expect("only equivalent annual raw periods may bind");
    store.bind_organizer_plan_run(binding.clone()).expect("same annual binding is idempotent");
    let mut collision = annual_request.clone();
    collision.run_id = "annual-raw-collision-run".to_owned();
    collision.job_id = "annual-raw-collision-job".to_owned();
    collision.window_start_unix_ms = midnight("2026-01-01");
    collision.window_end_exclusive_unix_ms = midnight("2027-01-01");
    assert_eq!(store.claim_period(collision).unwrap_err().diagnostic_code(), "xingshi.formal.yearly_period_conflict");
    let mut wrong = annual_request;
    wrong.run_id = "annual-wrong-year-run".to_owned();
    wrong.job_id = "annual-wrong-year-job".to_owned();
    wrong.period_key = "2027".to_owned();
    wrong.window_start_unix_ms = midnight("2026-01-01");
    wrong.window_end_exclusive_unix_ms = midnight("2027-01-01");
    let wrong_run = store.claim_period(wrong).unwrap().run;
    let mut wrong_binding = binding;
    wrong_binding.run_id = wrong_run.run_id;
    assert!(store.bind_organizer_plan_run(wrong_binding).is_err());
    manager.stop(StopReason::ApplicationShutdown).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
    std::fs::remove_dir_all(root).expect("organizer_calendar_acceptance::due_kind_order_and_monthly_completed_source_boundaries: expected the operation to succeed");
}
