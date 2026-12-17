use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{NaiveDate, TimeZone};
use chrono_tz::Tz;
use postgres::Client;
use serde_json::{Value, json};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BarrierStatus, BindFormalSourceRequest, ClaimPeriodRequest, FinishStepRequest,
    FormalBarrierKind, FormalMemoryBundleReceipt, FormalRunRecord, FormalRunStatus,
    FormalSourceBindingReceipt, FormalStepKind, FormalStepStatus, FormalTaskKind,
    MAX_FORMAL_FRAGMENT_BYTES, P0_READING_VIEW_POLICY_ID, PostgresHostBusinessBundleService,
    PostgresXingshiFormalStore, ProposalEnvelope, RecordBarrierRequest,
    RestrictedReadingViewReceipt, SidecarManifestReceipt, StagedProposalNode, StartStepRequest,
    UpsertFormalSettingsRequest, XINGSHI_FORMAL_BINDING_PROFILE_ID, XingshiFormalError,
    XingshiFormalErrorKind, restricted_reading_view_receipt_sha256,
    sidecar_manifest_receipt_sha256, staged_proposal_aggregate_sha256, validate_proposal_envelope,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const SOURCE_SHA: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const NOW: u64 = 1_800_000_000_000;
const TASK: FormalTaskKind = FormalTaskKind::DailyCognitionAndTemporaryKnowledge;

fn manifest(bundle: &FormalMemoryBundleReceipt) -> SidecarManifestReceipt {
    let mut reading = RestrictedReadingViewReceipt {
        schema_version: 2,
        projection_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
        input_ref: format!("{}-manifest", bundle.run_id),
        input_sha256: "d".repeat(64),
        projection_ref: format!("{}-projection", bundle.run_id),
        projection_sha256: SOURCE_SHA.to_owned(),
        fragment_max_bytes: MAX_FORMAL_FRAGMENT_BYTES,
        batches: Vec::new(),
        allowed_source_refs: Vec::new(),
        total_chars: 0,
        non_tool_chars: 0,
        tool_chars: 0,
        tool_activity_present: false,
        tool_chain_count: 0,
        suppressed_chain_count: 0,
        tool_record_count: 0,
        suppressed_tool_record_count: 0,
        tool_ratio_micros: 0,
        target_ratio_micros: 50_000,
        hard_limit_ratio_micros: 100_000,
        receipt_sha256: String::new(),
    };
    reading.receipt_sha256 =
        restricted_reading_view_receipt_sha256(&reading).expect("reading hash");
    let mut receipt = SidecarManifestReceipt {
        schema_version: 1,
        run_id: bundle.run_id.clone(),
        period_key: bundle.period_key.clone(),
        source_fingerprint_sha256: bundle.source_fingerprint_sha256.clone(),
        target_journal_binding: bundle.target_journal_binding.clone(),
        manifest_ref: reading.input_ref.clone(),
        manifest_sha256: reading.input_sha256.clone(),
        reading_view: reading,
        receipt_sha256: String::new(),
    };
    receipt.receipt_sha256 = sidecar_manifest_receipt_sha256(&receipt).expect("manifest hash");
    receipt
}

fn complete_step(
    store: &PostgresXingshiFormalStore,
    run: &FormalRunRecord,
    id: &str,
    kind: FormalStepKind,
    input: &str,
    output: &str,
    artifacts: Vec<String>,
    now: u64,
) {
    store
        .start_step(StartStepRequest {
            run_id: run.run_id.clone(),
            step_id: id.to_owned(),
            step_kind: kind,
            attempt: 1,
            input_sha256: input.to_owned(),
            input_artifact_refs: artifacts,
            now_unix_ms: now,
        })
        .expect("start fixture step");
    store
        .finish_step(FinishStepRequest {
            run_id: run.run_id.clone(),
            step_id: id.to_owned(),
            attempt: 1,
            input_sha256: input.to_owned(),
            status: FormalStepStatus::Completed,
            output_sha256: Some(output.to_owned()),
            output_artifact_ref: Some(format!("{id}-output")),
            beichen_run_id: Some("knowledge-fixture".to_owned()),
            error_code: None,
            now_unix_ms: now + 1,
        })
        .expect("finish fixture step");
}

fn barrier(store: &PostgresXingshiFormalStore, run: &FormalRunRecord, kind: FormalBarrierKind) {
    store
        .record_barrier(RecordBarrierRequest {
            run_id: run.run_id.clone(),
            barrier_id: format!("fixture-{kind:?}"),
            barrier_kind: kind,
            status: BarrierStatus::Satisfied,
            evidence: json!({"fixture": true}),
            now_unix_ms: NOW + 800,
        })
        .expect("record fixture barrier");
}

fn stage(
    store: &PostgresXingshiFormalStore,
    sources: &PostgresHostBusinessBundleService,
    inspect: &mut Client,
    workspace: &str,
    knowledge: Value,
) -> FormalRunRecord {
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: workspace.to_owned(),
            enabled: true,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: NOW,
        })
        .expect("fixture settings");
    let day = NaiveDate::from_ymd_opt(2026, 10, 13).unwrap();
    let timezone: Tz = "Asia/Hong_Kong".parse().unwrap();
    let start = timezone
        .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .unwrap();
    let end = timezone
        .from_local_datetime(&day.succ_opt().unwrap().and_hms_opt(0, 0, 0).unwrap())
        .single()
        .unwrap();
    let run = store
        .claim_period(ClaimPeriodRequest {
            run_id: format!("{workspace}-run"),
            job_id: format!("{workspace}-job"),
            workspace_id: workspace.to_owned(),
            task_kind: TASK,
            period_key: "2026-10-13".to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: start.timestamp_millis() as u64,
            window_end_exclusive_unix_ms: end.timestamp_millis() as u64,
            graph_id: "knowledge-fixture".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id": "test", "model_id": "test", "generation": 1}),
            source_selection: None,
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: NOW,
        })
        .expect("claim knowledge fixture")
        .run;
    let bundle = sources
        .freeze_formal_memory_source_bundle(&run.run_id)
        .expect("freeze source");
    let source_manifest = manifest(&bundle);
    let run = store
        .bind_formal_source(BindFormalSourceRequest {
            run_id: run.run_id.clone(),
            expected_run_revision: run.revision,
            source: FormalSourceBindingReceipt::FormalMemoryBundle {
                bundle: Box::new(bundle),
                manifest: Box::new(source_manifest),
            },
            now_unix_ms: NOW + 100,
        })
        .unwrap_or_else(|error| panic!("bind knowledge fixture source for {workspace}: {error:?}"));
    complete_step(
        store,
        &run,
        "01-preflight",
        FormalStepKind::Preflight,
        &"1".repeat(64),
        &"2".repeat(64),
        vec![],
        NOW + 200,
    );
    complete_step(
        store,
        &run,
        "02-source-manifest",
        FormalStepKind::SourceManifest,
        SOURCE_SHA,
        &"4".repeat(64),
        vec![],
        NOW + 300,
    );
    barrier(store, &run, FormalBarrierKind::SourceFrozen);
    let binding: String = inspect
        .query_one(
            "SELECT binding_id FROM yichen_xingshi.formal_source_bindings WHERE run_id=$1",
            &[&run.run_id],
        )
        .expect("trusted source binding")
        .get(0);
    complete_step(
        store,
        &run,
        "03-daily-cognition-and-temporary-knowledge",
        FormalStepKind::DailyCognitionAndTemporaryKnowledge,
        SOURCE_SHA,
        &"5".repeat(64),
        vec![binding],
        NOW + 500,
    );
    let envelope: ProposalEnvelope = serde_json::from_value(json!({
        "schema_version": 1, "run_id": run.run_id, "step_id": "04-contribution-commit",
        "source_manifest_sha256": SOURCE_SHA, "proposal_mode": "task_bound_direct", "events": [],
        "cognitions": [], "cognition_revisions": [], "relationships": [], "temporary_knowledge": knowledge,
        "organizations": [], "organization_memberships": [], "journals": [], "self_reflection": null,
    })).expect("knowledge envelope");
    let node = StagedProposalNode {
        run_id: run.run_id.clone(),
        source_manifest_sha256: SOURCE_SHA.to_owned(),
        parent_step_id: "03-daily-cognition-and-temporary-knowledge".to_owned(),
        parent_output_sha256: "5".repeat(64),
        batches: vec![validate_proposal_envelope(envelope).expect("validate knowledge operations")],
    };
    let aggregate =
        staged_proposal_aggregate_sha256(std::slice::from_ref(&node)).expect("aggregate hash");
    store
        .start_step(StartStepRequest {
            run_id: run.run_id.clone(),
            step_id: "04-contribution-commit".to_owned(),
            step_kind: FormalStepKind::ContributionCommit,
            attempt: 1,
            input_sha256: aggregate.clone(),
            input_artifact_refs: vec![],
            now_unix_ms: NOW + 600,
        })
        .expect("start staged commit");
    let receipt = store
        .commit_staged_proposals(
            std::slice::from_ref(&node),
            "04-contribution-commit",
            NOW + 700,
        )
        .expect("stage without business mutation");
    let replay = store
        .commit_staged_proposals(&[node], "04-contribution-commit", NOW + 701)
        .expect("idempotent staged commit");
    assert_eq!(receipt.commit_id, replay.commit_id);
    assert_eq!(receipt.commit_sha256, replay.commit_sha256);
    barrier(store, &run, FormalBarrierKind::ProposalValidated);
    store
        .finish_step(FinishStepRequest {
            run_id: run.run_id.clone(),
            step_id: "04-contribution-commit".to_owned(),
            attempt: 1,
            input_sha256: aggregate,
            status: FormalStepStatus::Completed,
            output_sha256: Some(receipt.output_sha256),
            output_artifact_ref: Some(receipt.commit_id),
            beichen_run_id: Some("knowledge-fixture".to_owned()),
            error_code: None,
            now_unix_ms: NOW + 900,
        })
        .expect("finish staged commit");
    store
        .start_step(StartStepRequest {
            run_id: run.run_id.clone(),
            step_id: "05-finalize".to_owned(),
            step_kind: FormalStepKind::Finalize,
            attempt: 1,
            input_sha256: "6".repeat(64),
            input_artifact_refs: vec![],
            now_unix_ms: NOW + 1_000,
        })
        .expect("start final atomic commit");
    run
}

fn seed(inspect: &mut Client, workspace: &str) {
    for (id, content, revision) in [
        ("knowledge-update", "o".repeat(60_000), 7_i64),
        ("knowledge-delete", "Incorrect general fact".to_owned(), 9),
        ("knowledge-identical", "Known concept".to_owned(), 11),
    ] {
        inspect.execute(
            "INSERT INTO yichen_xingshi.temporary_knowledge_records
             (workspace_id,knowledge_id,content,classification_basis,notes,tags_json,source_refs_json,
              recorded_at_unix_ms,write_lease_id,created_at_unix_ms,revision,updated_at_unix_ms)
             VALUES($1,$2,$3,'General knowledge','Original notes','[\"concept\"]'::jsonb,'[]'::jsonb,
                    1,'formal:original-task',1,$4,$4)",
            &[&workspace, &id, &content, &revision],
        ).expect("seed task-created knowledge with optional references");
    }
}

fn count(inspect: &mut Client, workspace: &str, id: &str) -> i64 {
    inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.temporary_knowledge_records
        WHERE workspace_id=$1 AND knowledge_id=$2",
            &[&workspace, &id],
        )
        .unwrap()
        .get(0)
}

fn verify_journal_initial_periods(
    store: &PostgresXingshiFormalStore,
    sources: &PostgresHostBusinessBundleService,
    inspect: &mut Client,
) {
    use yichen_xingshi_runtime::{
        BindOrganizerPlanRunRequest, ClaimNextOrganizerPlanRequest, EnsureOrganizerPlanRequest,
        FailOrganizerPlanRequest, FormalMemoryM01PageEntry, FormalMemoryM01PageRequest,
        OrganizerTaskKind, OrganizerWriteLeaseRequest, OrganizerWriteScope,
        ReadingIncrementFenceDisposition, ReadingIncrementSnapshotRequest,
        ReleaseOrganizerWriteLeaseRequest, journal_period_window_unix_ms,
    };
    let at = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .timestamp_millis() as u64
    };
    let workspace = "journal-initial-period";
    let now = at("2026-10-15T12:00:00+08:00");
    let snapshot = |fence_id: &str, observed_at| {
        store
            .read_formal_memory_increment_fenced(ReadingIncrementSnapshotRequest {
                workspace_id: workspace.to_owned(),
                fence_id: fence_id.to_owned(),
                holder_id: "date-reader".to_owned(),
                lease_duration_ms: 60_000,
                history_generation: None,
                after_origin_m01_seq: 0,
                max_records: 10,
                max_output_bytes: 1_048_576,
                now_unix_ms: observed_at,
            })
            .expect("reading admission and its locked recheck agree")
    };
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: workspace.to_owned(),
            enabled: true,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: at("2026-10-01T00:00:00+08:00"),
        })
        .unwrap();
    let request = |id: &str, kind, key: &str, execution| {
        let (start, end) = journal_period_window_unix_ms(kind, key, "Asia/Hong_Kong").unwrap();
        ClaimPeriodRequest {
            run_id: id.to_owned(),
            job_id: format!("{id}-job"),
            workspace_id: workspace.to_owned(),
            task_kind: kind,
            period_key: key.to_owned(),
            trigger_kind: "scheduled".to_owned(),
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: start,
            window_end_exclusive_unix_ms: end,
            graph_id: "journal-date-fixture".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id":"test","model_id":"test","generation":1}),
            source_selection: None,
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: execution,
        }
    };
    for kind in [
        FormalTaskKind::WeeklyJournal,
        FormalTaskKind::MonthlyJournal,
    ] {
        let key = if kind == FormalTaskKind::WeeklyJournal {
            "2026-W42"
        } else {
            "2026-10"
        };
        for trigger in ["manual", "scheduled"] {
            let mut empty = request("journal-empty", kind, key, now);
            empty.trigger_kind = trigger.to_owned();
            assert_eq!(
                store.claim_period(empty).unwrap_err().diagnostic_code(),
                "xingshi.manual.no_memory_yet"
            );
        }
    }
    let empty_plan = EnsureOrganizerPlanRequest {
        plan_id: "journal-empty-plan".to_owned(),
        workspace_id: workspace.to_owned(),
        task_kind: OrganizerTaskKind::Weekly,
        period_key: "2026-W42".to_owned(),
        cutoff_end_unix_ms: at("2026-10-19T00:00:00+08:00"),
        due_at_unix_ms: at("2026-10-19T00:10:00+08:00"),
        now_unix_ms: now,
    };
    assert_eq!(
        store
            .ensure_organizer_plan(empty_plan)
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.manual.no_memory_yet"
    );
    for (id, kind, key, cutoff, priority, status) in [
        (
            "journal-pre-origin-plan",
            "weekly",
            "2026-W41",
            "2026-10-12T00:00:00+08:00",
            40_i16,
            "pending",
        ),
        (
            "journal-pre-origin-month-plan",
            "monthly",
            "2026-09",
            "2026-10-01T00:00:00+08:00",
            50_i16,
            "failed",
        ),
        (
            "journal-completed-history-plan",
            "monthly",
            "2026-08",
            "2026-09-01T00:00:00+08:00",
            50_i16,
            "completed",
        ),
    ] {
        inspect.execute("INSERT INTO yichen_xingshi.organizer_plans(plan_id,workspace_id,task_kind,period_key,cutoff_end_unix_ms,
            due_at_unix_ms,priority,status,created_at_unix_ms,updated_at_unix_ms)
            VALUES($1,$2,$3,$4,$5,$5,$6,$7,$8,$8)",
            &[&id, &workspace, &kind, &key, &(at(cutoff) as i64), &priority, &status, &(now as i64)]).unwrap();
    }
    inspect
        .execute(
            "UPDATE yichen_xingshi.organizer_plans SET error_code='fixture_pre_origin'
        WHERE plan_id='journal-pre-origin-month-plan'",
            &[],
        )
        .unwrap();
    let empty_status = store.organizer_schedule_status(workspace, now).unwrap();
    for task in empty_status.task_statuses.iter().filter(|task| {
        matches!(
            task.task_kind,
            OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly
        )
    }) {
        assert_eq!(task.next_due_at_unix_ms, None);
        assert_eq!(task.pending_plan_count, 0);
        assert!(
            !task.missing_or_pending,
            "unavailable journal periods are not missing work"
        );
        assert_eq!(
            task.failed_plan_id, None,
            "an ineligible unbound failed plan is not a retry target"
        );
    }
    assert_eq!(
        empty_status
            .task_statuses
            .iter()
            .find(|task| task.task_kind == OrganizerTaskKind::Monthly)
            .unwrap()
            .last_completed_cutoff_unix_ms,
        Some(at("2026-09-01T00:00:00+08:00")),
        "completed historical plan evidence remains visible"
    );
    assert!(
        empty_status
            .task_statuses
            .iter()
            .find(|task| task.task_kind == OrganizerTaskKind::DailyEvent)
            .unwrap()
            .missing_or_pending,
        "first-memory gating does not change the daily lane"
    );
    let empty_read = snapshot("journal-empty-history-read", now);
    assert_eq!(
        empty_read.disposition,
        ReadingIncrementFenceDisposition::Acquired
    );
    assert!(
        empty_read.records.is_empty(),
        "ineligible unbound journals cannot block an empty library's reader"
    );
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(),
            lease_id: "journal-date-ingest".to_owned(),
            holder_id: "date-fixture".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms: now,
        })
        .unwrap()
        .unwrap();
    let information = "journal-first-memory";
    let final_hash = "f".repeat(64);
    store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
        workspace_id: workspace.to_owned(), write_lease_id: "journal-date-ingest".to_owned(), source_cursor: 0,
        next_source_cursor: 1, source_high_watermark: 1, ingested_at_unix_ms: now,
        entries: vec![FormalMemoryM01PageEntry {
            origin_m01_seq: 1, information_id: information.to_owned(), final_hash: final_hash.clone(), journal_content_hash: "b".repeat(64),
            inline_snapshot: json!({
                "schema_name":"beichen.final_standard_information","schema_version":"1.0","information_id":information,
                "final_hash":final_hash,"category":"human_message","direction":"inbound",
                "received_at":"2026-10-12T10:00:00+08:00","experience_order":1,
                "path":{"ingress_domain":"external_channel","stable_endpoint":"qq:room","activity_scope":"room"},
                "actor":{"kind":"human","channel_account_id":"date-user"},
                "target":{"kind":"direct_session","target_id":"target","thread_id":"thread"},
                "audience":{"visibility":"direct","channel_account_ids":["date-user"]},
                "content":[{"kind":"text","part_id":"p1","text":"The first experience"}],"relations":[],
                "runtime":{"run_id":"date-fixture"},
                "identity":{"status":"resolved","revision":"v1","evidence":[{"provider":"test","evidence_id":"identity"}],"canonical_subject_id":"date-user"},
                "governance":{"status":"resolved","revision":"v1","evidence":[{"provider":"test","evidence_id":"governance"}],"administrative_identity":false},
                "completeness":{"status":"complete","reasons":[]},
                "source_proof":{"adapter":"qq","connector_id":"qq","protocol":"qq","normalization_version":"legacy-inbound-event-v1","external_message_id":"date-message"},
                "raw_evidence":{"status":"durable","sha256":"c".repeat(64),"reference":"evidence"},"source_revision":"test-v1"
            }),
        }],
    }).unwrap();
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(),
            lease_id: "journal-date-ingest".to_owned(),
            holder_id: "date-fixture".to_owned(),
            released_at_unix_ms: now,
        })
        .unwrap();
    let first = at("2026-10-12T10:00:00+08:00");
    assert_eq!(
        store.first_formal_memory_at_unix_ms(workspace).unwrap(),
        Some(first)
    );
    assert_eq!(
        store
            .first_formal_memory_at_unix_ms("another-workspace")
            .unwrap(),
        None
    );
    let first_read = snapshot("journal-pre-origin-read", now);
    assert_eq!(
        first_read.disposition,
        ReadingIncrementFenceDisposition::Acquired
    );
    assert_eq!(
        first_read.records.len(),
        1,
        "pre-origin week/month rows do not block committed memory reads"
    );
    inspect.execute("UPDATE yichen_xingshi.formal_memory_m01_watermarks SET highest_contiguous_origin_m01_seq=0 WHERE workspace_id=$1",
        &[&workspace]).unwrap();
    assert_eq!(
        store.first_formal_memory_at_unix_ms(workspace).unwrap(),
        None,
        "uncommitted origins do not establish a first memory"
    );
    inspect.execute("UPDATE yichen_xingshi.formal_memory_m01_watermarks SET highest_contiguous_origin_m01_seq=1 WHERE workspace_id=$1",
        &[&workspace]).unwrap();
    for (kind, key) in [
        (FormalTaskKind::WeeklyJournal, "2026-W41"),
        (FormalTaskKind::MonthlyJournal, "2026-09"),
    ] {
        assert_eq!(
            store
                .claim_period(request("journal-too-early", kind, key, now))
                .unwrap_err()
                .diagnostic_code(),
            "xingshi.manual.before_first_memory_period"
        );
    }
    assert_eq!(
        store
            .ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: "journal-rejected-old-plan".to_owned(),
                workspace_id: workspace.to_owned(),
                task_kind: OrganizerTaskKind::Weekly,
                period_key: "2026-W41".to_owned(),
                cutoff_end_unix_ms: at("2026-10-12T00:00:00+08:00"),
                due_at_unix_ms: at("2026-10-12T00:10:00+08:00"),
                now_unix_ms: now,
            })
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.formal.conflict",
        "an existing pre-origin period keeps its original plan identity"
    );
    assert_eq!(
        store
            .ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: "journal-rejected-new-old-plan".to_owned(),
                workspace_id: workspace.to_owned(),
                task_kind: OrganizerTaskKind::Weekly,
                period_key: "2026-W40".to_owned(),
                cutoff_end_unix_ms: at("2026-10-05T00:00:00+08:00"),
                due_at_unix_ms: at("2026-10-05T00:10:00+08:00"),
                now_unix_ms: now,
            })
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.manual.before_first_memory_period"
    );
    assert_eq!(
        store
            .claim_period(request(
                "journal-open",
                FormalTaskKind::WeeklyJournal,
                "2026-W42",
                now
            ))
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.manual.period_not_closed"
    );
    let first_week_end = at("2026-10-19T00:00:00+08:00");
    let first_plan = EnsureOrganizerPlanRequest {
        plan_id: "journal-first-week-plan".to_owned(),
        workspace_id: workspace.to_owned(),
        task_kind: OrganizerTaskKind::Weekly,
        period_key: "2026-W42".to_owned(),
        cutoff_end_unix_ms: first_week_end,
        due_at_unix_ms: first_week_end + 600_000,
        now_unix_ms: now,
    };
    store
        .ensure_organizer_plan(first_plan.clone())
        .expect("future plan is legal after the first period's cutoff");
    let pending_status = store.organizer_schedule_status(workspace, now).unwrap();
    let pending_week = pending_status
        .task_statuses
        .iter()
        .find(|task| task.task_kind == OrganizerTaskKind::Weekly)
        .unwrap();
    assert_eq!(pending_week.pending_plan_count, 1);
    assert_eq!(
        pending_week.next_due_at_unix_ms,
        Some(first_plan.due_at_unix_ms)
    );
    assert!(pending_week.missing_or_pending);
    let reading_at = first_week_end + 1_800_000;
    assert_eq!(
        snapshot("journal-eligible-pending-read", reading_at).disposition,
        ReadingIncrementFenceDisposition::Busy,
        "eligible due journals still drain before reading"
    );
    let admission = store
        .peek_next_organizer_plan(workspace, first_week_end + 1_800_000)
        .unwrap();
    assert_eq!(
        admission.plan.unwrap().plan_id,
        first_plan.plan_id,
        "old ineligible plans do not block legal ones"
    );
    let week_request = request(
        "journal-first-week-run",
        FormalTaskKind::WeeklyJournal,
        "2026-W42",
        first_week_end,
    );
    let week = store.claim_period(week_request.clone()).unwrap().run;
    let frozen = sources
        .freeze_formal_memory_source_bundle(&week.run_id)
        .unwrap();
    assert_eq!(frozen.organizer_input_manifest.members.len(), 1);
    store
        .ensure_organizer_plan(EnsureOrganizerPlanRequest {
            plan_id: "journal-later-daily-cursor".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: OrganizerTaskKind::DailyEvent,
            period_key: "2026-11-01".to_owned(),
            cutoff_end_unix_ms: at("2026-11-02T00:00:00+08:00"),
            due_at_unix_ms: at("2026-11-02T00:05:00+08:00"),
            now_unix_ms: now,
        })
        .unwrap();
    let periods = ["2026-W42", "2026-W43", "2026-W44"].map(str::to_owned);
    assert_eq!(
        store
            .missing_organizer_journal_periods(workspace, OrganizerTaskKind::Weekly, &periods, 1)
            .unwrap(),
        vec!["2026-W43"]
    );
    assert_eq!(
        store
            .missing_organizer_journal_periods(workspace, OrganizerTaskKind::Weekly, &periods, 10)
            .unwrap(),
        vec!["2026-W43", "2026-W44"]
    );
    let next_end =
        journal_period_window_unix_ms(FormalTaskKind::WeeklyJournal, "2026-W43", "Asia/Hong_Kong")
            .unwrap()
            .1;
    store
        .ensure_organizer_plan(EnsureOrganizerPlanRequest {
            plan_id: "journal-backfilled-week".to_owned(),
            workspace_id: workspace.to_owned(),
            task_kind: OrganizerTaskKind::Weekly,
            period_key: "2026-W43".to_owned(),
            cutoff_end_unix_ms: next_end,
            due_at_unix_ms: next_end + 600_000,
            now_unix_ms: now,
        })
        .expect("a weekly gap behind the daily cursor is filled without resetting any owner");
    assert_eq!(
        store
            .missing_organizer_journal_periods(workspace, OrganizerTaskKind::Weekly, &periods, 10)
            .unwrap(),
        vec!["2026-W44"]
    );
    let later = store
        .claim_period(request(
            "journal-empty-month",
            FormalTaskKind::MonthlyJournal,
            "2026-11",
            at("2026-12-01T00:00:00+08:00"),
        ))
        .unwrap()
        .run;
    assert!(
        sources
            .freeze_formal_memory_source_bundle(&later.run_id)
            .unwrap()
            .organizer_input_manifest
            .members
            .is_empty(),
        "an empty period after the first memory remains legal"
    );
    inspect.execute("INSERT INTO yichen_xingshi.formal_memory_history_heads(workspace_id,active_generation,updated_at_unix_ms)
        VALUES($1,1,$2) ON CONFLICT(workspace_id) DO UPDATE SET active_generation=1,updated_at_unix_ms=$2",
        &[&workspace, &(now as i64)]).unwrap();
    assert_eq!(
        store.first_formal_memory_at_unix_ms(workspace).unwrap(),
        None,
        "hidden history must not create a current starting period"
    );
    let replay = store
        .claim_period(week_request)
        .expect("old run ownership remains recoverable");
    assert_eq!(replay.run.run_id, week.run_id);
    assert_eq!(
        sources
            .freeze_formal_memory_source_bundle(&week.run_id)
            .unwrap(),
        frozen
    );
    assert_eq!(
        store
            .claim_period(request(
                "journal-new-empty-generation",
                FormalTaskKind::WeeklyJournal,
                "2026-W43",
                at("2026-10-26T00:00:00+08:00")
            ))
            .unwrap_err()
            .diagnostic_code(),
        "xingshi.manual.no_memory_yet"
    );
    assert_eq!(
        store
            .peek_next_organizer_plan(workspace, at("2026-11-02T01:00:00+08:00"))
            .unwrap()
            .plan
            .unwrap()
            .plan_id,
        "journal-later-daily-cursor",
        "empty current history cannot disable the daily scheduling lane"
    );
    let old_status: String = inspect.query_one("SELECT status FROM yichen_xingshi.organizer_plans WHERE plan_id='journal-pre-origin-plan'", &[]).unwrap().get(0);
    assert_eq!(
        old_status, "pending",
        "ineligible historical plans are skipped, never deleted or reset"
    );
    let hidden_history_read = snapshot("journal-hidden-history-read", reading_at);
    assert_eq!(
        hidden_history_read.disposition,
        ReadingIncrementFenceDisposition::Acquired
    );
    assert_eq!(hidden_history_read.history_generation, Some(1));
    assert!(
        hidden_history_read.records.is_empty(),
        "old unbound plans cannot lock reading after a history switch"
    );
    let hidden_status = store
        .organizer_schedule_status(workspace, reading_at)
        .unwrap();
    for task in hidden_status.task_statuses.iter().filter(|task| {
        matches!(
            task.task_kind,
            OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly
        )
    }) {
        assert_eq!(task.pending_plan_count, 0);
        assert_eq!(task.next_due_at_unix_ms, None);
        assert_eq!(task.failed_plan_id, None);
    }

    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(),
            lease_id: "journal-reading-write-guard".to_owned(),
            holder_id: "date-fixture".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms: reading_at,
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        snapshot("journal-live-write-read", reading_at).disposition,
        ReadingIncrementFenceDisposition::Busy,
        "date eligibility never bypasses a live write lease"
    );
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(),
            lease_id: "journal-reading-write-guard".to_owned(),
            holder_id: "date-fixture".to_owned(),
            released_at_unix_ms: reading_at,
        })
        .unwrap();

    inspect.execute("UPDATE yichen_xingshi.formal_memory_history_heads SET active_generation=0 WHERE workspace_id=$1", &[&workspace]).unwrap();
    let claimed = store
        .claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
            workspace_id: workspace.to_owned(),
            worker_id: "date-fixture".to_owned(),
            lease_id: "journal-reading-run-guard".to_owned(),
            lease_duration_ms: 60_000,
            now_unix_ms: reading_at,
        })
        .unwrap()
        .plan
        .unwrap();
    assert_eq!(claimed.plan_id, first_plan.plan_id);
    inspect.execute("UPDATE yichen_xingshi.formal_memory_history_heads SET active_generation=1 WHERE workspace_id=$1", &[&workspace]).unwrap();
    assert_eq!(
        snapshot("journal-running-read", reading_at).disposition,
        ReadingIncrementFenceDisposition::Busy,
        "active unbound running work remains protected without a current first memory"
    );
    let running_status = store
        .organizer_schedule_status(workspace, reading_at)
        .unwrap();
    assert_eq!(
        running_status
            .task_statuses
            .iter()
            .find(|task| task.task_kind == OrganizerTaskKind::Weekly)
            .unwrap()
            .pending_plan_count,
        1,
        "active running work remains in schedule truth"
    );
    store
        .bind_organizer_plan_run(BindOrganizerPlanRunRequest {
            plan_id: first_plan.plan_id.clone(),
            workspace_id: workspace.to_owned(),
            worker_id: "date-fixture".to_owned(),
            lease_id: "journal-reading-run-guard".to_owned(),
            run_id: week.run_id.clone(),
            bound_at_unix_ms: reading_at,
        })
        .unwrap();
    store
        .fail_organizer_plan(FailOrganizerPlanRequest {
            plan_id: first_plan.plan_id,
            workspace_id: workspace.to_owned(),
            worker_id: "date-fixture".to_owned(),
            lease_id: "journal-reading-run-guard".to_owned(),
            receipt_id: "journal-reading-bound-failure".to_owned(),
            error_code: "fixture_failed".to_owned(),
            failed_at_unix_ms: reading_at + 1,
        })
        .unwrap();
    let live_leases: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.organizer_workspace_leases
        WHERE workspace_id=$1 AND released_at_unix_ms IS NULL AND expires_at_unix_ms>$2",
            &[&workspace, &((reading_at + 2) as i64)],
        )
        .unwrap()
        .get(0);
    assert_eq!(live_leases, 0);
    assert_eq!(
        snapshot("journal-bound-failed-read", reading_at + 2).disposition,
        ReadingIncrementFenceDisposition::Busy,
        "a durable run binding protects unfinished recovery even after leases release"
    );
    let bound_status = store
        .organizer_schedule_status(workspace, reading_at + 2)
        .unwrap();
    let bound_week = bound_status
        .task_statuses
        .iter()
        .find(|task| task.task_kind == OrganizerTaskKind::Weekly)
        .unwrap();
    assert_eq!(bound_week.pending_plan_count, 1);
    assert_eq!(
        bound_week.failed_plan_id.as_deref(),
        Some("journal-first-week-plan")
    );
}

fn verify_internalized_revision_visibility(store: &PostgresXingshiFormalStore, db: &mut Client) {
    use yichen_xingshi_runtime::{KnowledgeListRequest, KnowledgeReadRequest, KnowledgeScope::*};

    let workspace = "internalization";
    let other = "other-workspace";
    let id = "knowledge-identical";
    seed(db, workspace);
    seed(db, other);
    let list = |ws: &str, scope| {
        store.list_knowledge(ws, &KnowledgeListRequest {
            scope, query: Some("Known concept".into()), limit: 1, offset: 0,
        }, false).unwrap()
    };
    let promote = |revision| {
        store.internalize_knowledge(workspace, "promote", NOW, serde_json::from_value(json!({
            "sources": [{"id": id, "revision": revision}],
            "entry": {"title": "Known concept", "content": "Reviewed"}
        })).unwrap())
    };
    assert_eq!(promote(10).unwrap_err().kind(), XingshiFormalErrorKind::Conflict);
    assert_eq!(list(workspace, Temporary).total, 1);
    assert_eq!(list(workspace, Formal).total, 0);
    let formal = promote(11).unwrap().record;
    assert_eq!(list(workspace, Formal).records[0].id, formal.id);
    assert_eq!(list(workspace, Temporary).total, 0);
    assert_eq!(list(workspace, Pending).total, 0);
    assert_eq!(list(other, Temporary).total, 1);
    assert_eq!(count(db, workspace, id), 1, "keep the original for provenance");
    assert_eq!(promote(11).unwrap_err().kind(), XingshiFormalErrorKind::Conflict);
    let read = KnowledgeReadRequest { scope: Temporary, id: id.into(), revision: Some(11), byte_offset: 0 };
    assert_eq!(store.read_knowledge(workspace, &read).unwrap_err().kind(), XingshiFormalErrorKind::NotFound);
    let query = serde_json::from_value(json!({
        "workspace_id": workspace, "dataset": "temporary_knowledge", "query_text": "Known concept",
        "limit": 10, "offset": 0, "max_output_bytes": 40960
    })).unwrap();
    assert_eq!(store.query_business_page(&query).unwrap()["records"], json!([]));
    let frozen = store.freeze_formal_task_targets::<XingshiFormalError>(
        workspace, TASK, &[], |_| unreachable!(),
    ).unwrap().unwrap();
    assert_eq!(frozen["temporary_knowledge"].as_array().unwrap().len(), 2);
    let next = store.write_knowledge(workspace, "new-revision", NOW + 1,
        serde_json::from_value(json!({
            "scope": "temporary", "target": {"id": id, "revision": 11},
            "title": "Known concept", "content": "Known concept revised"
        })).unwrap(),
    ).unwrap();
    assert_eq!(list(workspace, Pending).records[0].revision, next.record.revision);
    assert_eq!(store.query_business_page(&query).unwrap()["records"].as_array().unwrap().len(), 1);
    assert_eq!(list(workspace, Formal).records[0].revision, formal.revision);
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; uses only a fresh isolated cluster"]
fn formal_knowledge_lifecycle_is_atomic_versioned_and_idempotent() {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared test runtime"))
            .canonicalize()
            .expect("runtime path");
    let root = std::env::temp_dir().join(format!(
        "yichen-formal-knowledge-contract-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("new isolated root");
    let root = root.canonicalize().expect("canonical test root");
    let cluster = root.join("cluster");
    let credential =
        BootstrapCredential::from_secret("a".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .unwrap()
        .initialize(&credential)
        .expect("new cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().expect("isolated PostgreSQL");
    let catalog = manager.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new("6".repeat(32)).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).unwrap();
    catalog
        .apply_migrations(
            &target,
            &yichen_jobs::job_migration_set().expect("jobs migration set"),
        )
        .expect("install the real queue required by claim admission");
    catalog
        .apply_migrations(
            &target,
            &yichen_xingshi_runtime::xingshi_formal_migration_set().unwrap(),
        )
        .expect("install current fresh schema");
    let mut inspect = catalog.connect(&target).unwrap();
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).unwrap());
    let sources = PostgresHostBusinessBundleService::new(catalog.connect(&target).unwrap());
    for table in [
        "cognition_records",
        "temporary_knowledge_records",
        "relationship_records",
        "relationship_person_edges",
        "social_organizations",
        "social_organization_memberships",
    ] {
        let name = format!("{table}_source_refs_json_check");
        let constraint: String = inspect
            .query_one(
                "SELECT pg_get_constraintdef(oid) FROM pg_constraint
            WHERE connamespace='yichen_xingshi'::regnamespace AND conname=$1",
                &[&name],
            )
            .unwrap()
            .get(0);
        assert!(
            !constraint.contains("jsonb_array_length"),
            "{table}: {constraint}"
        );
    }

    verify_internalized_revision_visibility(&store, &mut inspect);
    let workspace = "knowledge-success";
    seed(&mut inspect, workspace);
    let frozen = store
        .freeze_formal_task_targets::<XingshiFormalError>(workspace, TASK, &[], |_| unreachable!())
        .expect("read-only knowledge snapshot")
        .expect("knowledge material");
    let update = frozen["temporary_knowledge"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["knowledge_id"] == "knowledge-update")
        .unwrap();
    assert_eq!(update["record_id"], update["knowledge_id"]);
    assert_eq!(update["content"].as_str().unwrap().len(), 60_000);
    assert_eq!(update["revision"], 7);
    assert_eq!(update["modified_at"], "1970-01-01T00:00:00.007Z");
    let run = stage(
        &store,
        &sources,
        &mut inspect,
        workspace,
        json!([
            {"knowledge_id": "knowledge-create", "content": "New concept"},
            {"knowledge_id": "knowledge-identical", "content": "Known concept", "classification_basis": "General knowledge",
             "notes": "Original notes", "tags": ["concept"]},
            {"operation": "update", "knowledge_id": "knowledge-update", "expected_revision": 7, "content": "Updated concept"},
            {"operation": "delete", "knowledge_id": "knowledge-delete", "expected_revision": 9}
        ]),
    );
    assert_eq!(count(&mut inspect, workspace, "knowledge-create"), 0);
    assert_eq!(count(&mut inspect, workspace, "knowledge-delete"), 1);
    assert!(
        store
            .finalize_run(
                &run.run_id,
                FormalRunStatus::Completed,
                json!({"fixture": true}),
                NOW + 1_100
            )
            .is_err(),
        "missing final barrier must roll back every business effect"
    );
    assert_eq!(count(&mut inspect, workspace, "knowledge-create"), 0);
    assert_eq!(count(&mut inspect, workspace, "knowledge-delete"), 1);
    barrier(&store, &run, FormalBarrierKind::CommitApplied);
    let receipt = store
        .finalize_run(
            &run.run_id,
            FormalRunStatus::Completed,
            json!({"fixture": true}),
            NOW + 1_200,
        )
        .expect("atomic create/update/delete");
    let replay = store
        .finalize_run(
            &run.run_id,
            FormalRunStatus::Completed,
            json!({"fixture": true}),
            NOW + 1_300,
        )
        .expect("completed receipt replay without reapplying delete");
    assert_eq!(receipt.receipt_id, replay.receipt_id);
    assert_eq!(receipt.result_sha256, replay.result_sha256);
    assert_eq!(count(&mut inspect, workspace, "knowledge-create"), 1);
    assert_eq!(count(&mut inspect, workspace, "knowledge-delete"), 0);
    let row = inspect
        .query_one(
            "SELECT content,notes,tags_json,source_refs_json,revision,recorded_at_unix_ms,
        created_at_unix_ms,write_lease_id FROM yichen_xingshi.temporary_knowledge_records
        WHERE workspace_id=$1 AND knowledge_id='knowledge-update'",
            &[&workspace],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>("content"), "Updated concept");
    assert_eq!(row.get::<_, String>("notes"), "Original notes");
    assert_eq!(row.get::<_, Value>("tags_json"), json!(["concept"]));
    assert_eq!(row.get::<_, Value>("source_refs_json"), json!([]));
    assert!(row.get::<_, i64>("revision") > 7);
    assert_eq!(row.get::<_, i64>("recorded_at_unix_ms"), 1);
    assert_eq!(row.get::<_, i64>("created_at_unix_ms"), 1);
    assert_eq!(
        row.get::<_, String>("write_lease_id"),
        "formal:original-task"
    );
    let revision: i64 = inspect
        .query_one(
            "SELECT revision FROM yichen_xingshi.temporary_knowledge_records
        WHERE workspace_id=$1 AND knowledge_id='knowledge-identical'",
            &[&workspace],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        revision, 11,
        "idempotent create must not rewrite an existing record"
    );

    for (workspace, operation) in [
        ("knowledge-update-conflict", "update"),
        ("knowledge-delete-conflict", "delete"),
    ] {
        seed(&mut inspect, workspace);
        let mut target_operation = json!({"operation": operation, "knowledge_id": "knowledge-update", "expected_revision": 7});
        if operation == "update" {
            target_operation["content"] = json!("Stale overwrite");
        }
        let run = stage(
            &store,
            &sources,
            &mut inspect,
            workspace,
            json!([
                {"knowledge_id": "knowledge-create", "content": "Must roll back"}, target_operation
            ]),
        );
        inspect.execute("UPDATE yichen_xingshi.temporary_knowledge_records SET content='Concurrent edit',revision=8,
            updated_at_unix_ms=8 WHERE workspace_id=$1 AND knowledge_id='knowledge-update'", &[&workspace]).unwrap();
        barrier(&store, &run, FormalBarrierKind::CommitApplied);
        let error = store
            .finalize_run(
                &run.run_id,
                FormalRunStatus::Completed,
                json!({"fixture": true}),
                NOW + 1_200,
            )
            .expect_err("frozen version must not overwrite or delete a concurrent change");
        assert_eq!(error.kind(), XingshiFormalErrorKind::Conflict);
        assert_eq!(count(&mut inspect, workspace, "knowledge-create"), 0);
        let row = inspect
            .query_one(
                "SELECT content,revision FROM yichen_xingshi.temporary_knowledge_records
            WHERE workspace_id=$1 AND knowledge_id='knowledge-update'",
                &[&workspace],
            )
            .unwrap();
        assert_eq!(row.get::<_, String>("content"), "Concurrent edit");
        assert_eq!(row.get::<_, i64>("revision"), 8);
        let (staged, receipts, progress): (i64, i64, i64) = {
            let row = inspect.query_one("SELECT
                (SELECT count(*) FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id=$1),
                (SELECT count(*) FROM yichen_xingshi.run_receipts WHERE run_id=$1),
                (SELECT count(*) FROM yichen_xingshi.formal_run_source_activations WHERE run_id=$1)", &[&run.run_id]).unwrap();
            (row.get(0), row.get(1), row.get(2))
        };
        assert_eq!((staged, receipts, progress), (1, 0, 0));
    }
    let workspace = "knowledge-create-conflict";
    seed(&mut inspect, workspace);
    let run = stage(
        &store,
        &sources,
        &mut inspect,
        workspace,
        json!([
            {"knowledge_id": "knowledge-create", "content": "Must roll back"},
            {"knowledge_id": "knowledge-identical", "content": "Different concept"}
        ]),
    );
    barrier(&store, &run, FormalBarrierKind::CommitApplied);
    assert_eq!(
        store
            .finalize_run(
                &run.run_id,
                FormalRunStatus::Completed,
                json!({"fixture": true}),
                NOW + 1_200
            )
            .expect_err("same ID is not permission to replace different data")
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    assert_eq!(count(&mut inspect, workspace, "knowledge-create"), 0);

    verify_journal_initial_periods(&store, &sources, &mut inspect);

    drop(sources);
    drop(store);
    drop(inspect);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop only the isolated cluster");
    fs::remove_dir_all(root).expect("remove the newly created isolated test data");
}
