use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

use super::*;
use crate::{
    ClaimPeriodRequest, FormalMemoryM01PageEntry, FormalMemoryM01PageRequest,
    OrganizerWriteLeaseRequest, OrganizerWriteScope, PostgresXingshiFormalStore,
    UpsertFormalSettingsRequest, XINGSHI_FORMAL_BINDING_PROFILE_ID, xingshi_formal_migration_set,
};

const WORKSPACE: &str = "source-date-workspace";

fn entry(seq: u64, timestamp: &str) -> FormalMemoryM01PageEntry {
    let information_id = format!("source-date-information-{seq}");
    let final_hash = format!("{seq:064x}");
    FormalMemoryM01PageEntry {
        origin_m01_seq: seq,
        information_id: information_id.clone(),
        final_hash: final_hash.clone(),
        journal_content_hash: "b".repeat(64),
        inline_snapshot: json!({
            "schema_name": "beichen.final_standard_information", "schema_version": "1.0",
            "information_id": information_id, "final_hash": final_hash,
            "category": "human_message", "direction": "inbound",
            "received_at": timestamp, "experience_order": seq,
            "path": {"ingress_domain": "external_channel", "stable_endpoint": "qq:room", "activity_scope": "room"},
            "actor": {"kind": "human", "channel_account_id": "test-user"},
            "target": {"kind": "direct_session", "target_id": "target", "thread_id": "thread"},
            "audience": {"visibility": "direct", "channel_account_ids": ["test-user"]},
            "content": [{"kind": "text", "part_id": "p1", "text": "conversation"}],
            "relations": [], "runtime": {"run_id": "test-run"},
            "identity": {"status": "resolved", "revision": "v1", "evidence": [{"provider": "test", "evidence_id": "identity"}], "canonical_subject_id": "test-user"},
            "governance": {"status": "resolved", "revision": "v1", "evidence": [{"provider": "test", "evidence_id": "governance"}], "administrative_identity": false},
            "completeness": {"status": "complete", "reasons": []},
            "source_proof": {"adapter": "qq", "connector_id": "qq", "protocol": "qq", "normalization_version": "legacy-inbound-event-v1", "external_message_id": "message"},
            "raw_evidence": {"status": "durable", "sha256": "c".repeat(64), "reference": "evidence"},
            "source_revision": "test-v1"
        }),
    }
}

fn seal(mut bundle: FormalMemoryBundleReceipt) -> FormalMemoryBundleReceipt {
    let manifest = &mut bundle.organizer_input_manifest;
    manifest.manifest_sha256 = organizer_input_manifest_sha256(
        manifest.m01_cutoff_seq,
        manifest.organizer_input_cutoff_seq,
        manifest.selection_rule_version,
        &manifest.members,
    )
    .expect("test organizer-input manifest should hash canonically");
    let source = FormalMemoryBundleSourceFingerprint {
        source_selection: bundle.source_selection.clone(),
        schema_version: bundle.schema_version,
        workspace_id: bundle.workspace_id.clone(),
        task_kind: bundle.task_kind,
        period_key: bundle.period_key.clone(),
        timezone_name: bundle.timezone_name.clone(),
        window_start_unix_ms: bundle.window_start_unix_ms,
        window_end_exclusive_unix_ms: bundle.window_end_exclusive_unix_ms,
        organizer_input_manifest: bundle.organizer_input_manifest.clone(),
    };
    bundle.source_fingerprint_sha256 =
        canonical_sha256(&source).expect("test bundle fingerprint should hash canonically");
    let fingerprint = FormalMemoryBundleFingerprint {
        source_selection: bundle.source_selection.clone(),
        schema_version: bundle.schema_version,
        run_id: bundle.run_id.clone(),
        workspace_id: bundle.workspace_id.clone(),
        task_kind: bundle.task_kind,
        period_key: bundle.period_key.clone(),
        timezone_name: bundle.timezone_name.clone(),
        window_start_unix_ms: bundle.window_start_unix_ms,
        window_end_exclusive_unix_ms: bundle.window_end_exclusive_unix_ms,
        source_fingerprint_sha256: bundle.source_fingerprint_sha256.clone(),
        target_journal_binding: bundle.target_journal_binding.clone(),
        organizer_input_manifest: bundle.organizer_input_manifest.clone(),
    };
    bundle.bundle_sha256 =
        canonical_sha256(&fingerprint).expect("test bundle fingerprint should hash canonically");
    bundle.bundle_id = format!(
        "xmbundle_{}",
        sha256_parts(&[&bundle.run_id, &bundle.period_key, &bundle.bundle_sha256])
    );
    bundle
}

fn selected(bundle: &FormalMemoryBundleReceipt) -> Vec<u64> {
    bundle
        .organizer_input_manifest
        .members
        .iter()
        .map(|member| member.organizer_input_seq)
        .collect()
}

fn complete_source_fixture(client: &mut Client, run_id: &str, now: u64) {
    client
        .execute(
            "UPDATE yichen_xingshi.formal_runs SET status='completed' WHERE run_id=$1",
            &[&run_id],
        )
        .expect("test database fixture statement should execute");
    client.execute("INSERT INTO yichen_xingshi.formal_steps(run_id,step_id,step_kind,status,attempt,input_sha256,output_sha256,input_artifact_refs_json,started_at_unix_ms,finished_at_unix_ms) VALUES($1,'fixture-commit','contribution_commit','completed',1,$2,$2,'[]',$3,$3)", &[&run_id, &"a".repeat(64), &(now as i64)]).expect("test database fixture statement should execute");
    let commit_id = format!("commit-{run_id}");
    client.execute("INSERT INTO yichen_xingshi.commit_receipts(commit_id,run_id,step_id,output_sha256,row_counts_json,commit_sha256,committed_at_unix_ms) VALUES($1,$2,'fixture-commit',$3,'{}',$3,$4)", &[&commit_id, &run_id, &"a".repeat(64), &(now as i64)]).expect("test database fixture statement should execute");
    client.execute("INSERT INTO yichen_xingshi.run_receipts(receipt_id,run_id,status,barrier_summary_json,commit_ids_json,result_json,result_sha256,completed_at_unix_ms) VALUES($1,$2,'completed','{}',$3,'{}',$4,$5)", &[&format!("receipt-{run_id}"), &run_id, &json!([commit_id]), &"a".repeat(64), &(now as i64)]).expect("test database fixture statement should execute");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated PostgreSQL cluster"]
fn organizer_source_dates_preserve_backlog_and_reject_out_of_window_manifest_members() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after the Unix epoch")
        .as_millis();
    let root = std::env::temp_dir().join(format!(
        "yichen-source-dates-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir(&root).expect("new isolated temporary test root should be created");
    let root = root
        .canonicalize()
        .expect("temporary test root should resolve to a canonical path");
    let credential = BootstrapCredential::from_secret("e".repeat(64))
        .expect("test bootstrap credential should pass validation");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("test cluster initializer should accept the runtime path")
        .initialize(&credential)
        .expect("isolated PostgreSQL test cluster should initialize");
    let mut manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential)
        .expect("test PostgreSQL process manager should be constructed");
    manager
        .start()
        .expect("isolated PostgreSQL test cluster should start");
    let catalog = manager
        .database_catalog()
        .expect("started PostgreSQL test manager should expose its catalog");
    let key = WorkspaceDatabaseKey::new("7".repeat(32))
        .expect("test workspace database key should be valid");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .ensure_workspace_database(&key)
        .expect("isolated workspace database should be created");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migration set should be available"),
        )
        .expect("isolated formal schema should migrate");
    catalog
        .apply_migrations(&target, &yichen_jobs::job_migration_set().expect("jobs migration set"))
        .expect("manual admission requires the real framework queue schema");
    let store = PostgresXingshiFormalStore::new(
        catalog
            .connect(&target)
            .expect("test workspace database connection should succeed"),
    );
    let business = PostgresHostBusinessBundleService::new(
        catalog
            .connect(&target)
            .expect("test workspace database connection should succeed"),
    );
    let mut inspect = catalog
        .connect(&target)
        .expect("test workspace database connection should succeed");
    let now = chrono::DateTime::parse_from_rfc3339("2026-09-08T12:00:00+08:00")
        .expect("fixed test timestamp should parse")
        .timestamp_millis() as u64;
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: WORKSPACE.to_owned(),
            enabled: true,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("test formal-memory settings should persist");
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE.to_owned(),
            lease_id: "date-ingest".to_owned(),
            holder_id: "date-test".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms: now,
        })
        .expect("formal-memory test write lease should be acquired")
        .expect("optional test result should be present");
    let inputs = vec![
        entry(1, "2026-08-31T00:00:00+08:00"),
        entry(2, "2026-08-23T23:59:59.999+08:00"),
        entry(3, "2026-08-23T16:00:00Z"), // Exactly Monday in the workspace timezone.
        entry(4, "2026-08-30T23:59:59.999+08:00"),
        entry(5, "2026-09-01T00:00:00+08:00"),
    ];
    store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE.to_owned(),
            write_lease_id: "date-ingest".to_owned(),
            source_cursor: 0,
            next_source_cursor: 5,
            source_high_watermark: 5,
            entries: inputs,
            ingested_at_unix_ms: now,
        })
        .expect("valid formal-memory test page should ingest");
    let claim_request = |id: &str, task_kind, period: &str| {
        let (start, end) = formal_memory_window_for_timezone(task_kind, period, "Asia/Hong_Kong")
            .expect("test period should produce a valid timezone window");
        ClaimPeriodRequest {
            source_selection: None,
            run_id: id.to_owned(),
            job_id: format!("job-{id}"),
            workspace_id: WORKSPACE.to_owned(),
            task_kind,
            period_key: period.to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: start,
            window_end_exclusive_unix_ms: end,
            graph_id: "date-graph".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id":"test","model_id":"test","generation":1}),
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: now,
        }
    };
    let claim = |id: &str, kind, period: &str| {
        store
            .claim_period(claim_request(id, kind, period))
            .expect("valid source-date period should be claimed")
            .run
    };
    let run = claim("date-daily", FormalTaskKind::DailyEvent, "2026-08-30");
    let daily = business
        .freeze_formal_memory_source_bundle(&run.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(
        selected(&daily),
        vec![2, 3, 4],
        "daily retains earlier unconsumed backlog, not future records"
    );
    assert_eq!(
        business
            .freeze_formal_memory_source_bundle(&run.run_id)
            .expect("formal-memory source bundle should freeze"),
        daily
    );
    assert_eq!(daily.organizer_input_manifest.selection_rule_version, 1);
    FormalPrepareRequest::for_formal_memory_source_bundle(&run, &daily)
        .expect("formal-memory bundle should form a valid prepare request");
    for (id, kind) in [
        (
            "date-cognition",
            FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
        ),
        (
            "date-relationship",
            FormalTaskKind::DailyRelationshipAndOrganization,
        ),
    ] {
        let run = claim(id, kind, "2026-08-30");
        assert_eq!(
            selected(
                &business
                    .freeze_formal_memory_source_bundle(&run.run_id)
                    .expect("formal-memory source bundle should freeze")
            ),
            vec![2, 3, 4]
        );
    }
    let week_run = claim("date-week", FormalTaskKind::WeeklyJournal, "2026-W35");
    let week = business
        .freeze_formal_memory_source_bundle(&week_run.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(
        selected(&week),
        vec![3, 4],
        "weekly uses both inclusive start and exclusive end"
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_run_input_consumptions",
                &[]
            )
            .expect("test database query should return a row")
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_period_progress",
                &[]
            )
            .expect("test database query should return a row")
            .get::<_, i64>(0),
        0
    );

    // Fixture: a prior successful activation consumed only a higher sequence.
    // The next freeze must not treat that maximum as a contiguous low watermark.
    inspect.execute("INSERT INTO yichen_xingshi.formal_run_source_activations(run_id,workspace_id,task_kind,period_key,status,manifest_sha256,m01_cutoff_seq,organizer_input_cutoff_seq,activated_at_unix_ms) VALUES($1,$2,'daily_event','2026-08-30','completed',$3,5,5,$4)", &[&run.run_id, &WORKSPACE, &daily.organizer_input_manifest.manifest_sha256, &(now as i64)]).expect("test database fixture statement should execute");
    inspect.execute("INSERT INTO yichen_xingshi.formal_run_input_consumptions(workspace_id,period_kind,organizer_input_seq,run_id,disposition,consumed_at_unix_ms) VALUES($1,'daily_event',4,$2,'consumed',$3)", &[&WORKSPACE, &run.run_id, &(now as i64)]).expect("test database fixture statement should execute");
    let mut next_request = claim_request("date-next-day", FormalTaskKind::DailyEvent, "2026-08-31");
    next_request.trigger_kind = "scheduled".to_owned();
    let next_run = store.claim_period(next_request).expect("scheduled backlog source fixture").run;
    let next = business
        .freeze_formal_memory_source_bundle(&next_run.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(
        selected(&next),
        vec![1, 2, 3],
        "low-sequence unconsumed records survive a higher consumed sequence"
    );

    // Recreate valid hashes for an out-of-window frozen membership.
    // Rejection must be the window invariant, not incidental hash corruption.
    let mut invalid_daily = daily.clone();
    invalid_daily
        .organizer_input_manifest
        .members
        .insert(0, next.organizer_input_manifest.members[0].clone());
    let invalid_daily = seal(invalid_daily);
    validate_daily_input_manifest(&invalid_daily.organizer_input_manifest)
        .expect("constructed organizer-input manifest should validate");
    assert!(validate_formal_memory_bundle(&invalid_daily).is_err());
    assert!(FormalPrepareRequest::for_formal_memory_source_bundle(&run, &invalid_daily).is_err());
    assert!(
        FormalPrepareRequest::for_persisted_formal_memory_source_bundle(&run, &invalid_daily)
            .is_err()
    );
    let mut invalid_week = week.clone();
    invalid_week
        .organizer_input_manifest
        .members
        .insert(0, daily.organizer_input_manifest.members[0].clone());
    let invalid_week = seal(invalid_week);
    validate_daily_input_manifest(&invalid_week.organizer_input_manifest)
        .expect("constructed organizer-input manifest should validate");
    assert!(
        FormalPrepareRequest::for_persisted_formal_memory_source_bundle(&week_run, &invalid_week)
            .is_err()
    );
    assert_eq!(
        business
            .freeze_formal_memory_source_bundle(&run.run_id)
            .expect("formal-memory source bundle should freeze"),
        daily,
        "re-reading a valid frozen manifest never changes its membership after consumption"
    );

    let id_one = next.organizer_input_manifest.members[0]
        .canonical_memory_id
        .clone();
    let id_three = daily.organizer_input_manifest.members[1]
        .canonical_memory_id
        .clone();
    // Independent manual-source scenarios must not bypass another fixture's
    // real pending owner or pretend that a claimed run has completed.
    for manual_workspace in ["manual-range-workspace", "manual-unknown-workspace"] {
        store.upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: manual_workspace.to_owned(), enabled: true,
            timezone_name: "Asia/Hong_Kong".to_owned(), binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None, now_unix_ms: now,
        }).expect("independent manual workspace settings");
        let lease_id = format!("ingest-{manual_workspace}");
        store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: manual_workspace.to_owned(), lease_id: lease_id.clone(), holder_id: "date-test".to_owned(),
            scope: OrganizerWriteScope::FormalMemory, lease_duration_ms: 60_000, now_unix_ms: now,
        }).expect("manual fixture ingestion lease").expect("lease acquired");
        store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: manual_workspace.to_owned(), write_lease_id: lease_id, source_cursor: 0, next_source_cursor: 5,
            source_high_watermark: 5, entries: vec![
                entry(1, "2026-08-31T00:00:00+08:00"), entry(2, "2026-08-23T23:59:59.999+08:00"),
                entry(3, "2026-08-23T16:00:00Z"), entry(4, "2026-08-30T23:59:59.999+08:00"),
                entry(5, "2026-09-01T00:00:00+08:00"),
            ], ingested_at_unix_ms: now,
        }).expect("actual independent manual fixture memories");
    }
    let mut manual_request = claim_request(
        "manual-date-range",
        FormalTaskKind::DailyEvent,
        "2026-08-28",
    );
    manual_request.workspace_id = "manual-range-workspace".to_owned();
    manual_request.source_selection = Some(FormalSourceSelection {
        start_at: Some("2026-08-24T00:00:00".to_owned()),
        end_before: Some("2026-09-01T00:00:00+08:00".to_owned()),
        source_ids: vec![id_three.clone(), id_one.clone(), id_one.clone()],
    });
    let manual_run = store
        .claim_period(manual_request.clone())
        .expect("valid source-date period should be claimed")
        .run;
    let normalized = manual_run
        .source_selection
        .as_ref()
        .expect("claimed formal run should preserve its source selection");
    assert_eq!(
        normalized.start_at.as_deref(),
        Some("2026-08-23T16:00:00.000Z")
    );
    assert_eq!(normalized.source_ids.len(), 2);
    assert_eq!(
        store
            .get_run(&manual_run.run_id)
            .expect("claimed source-date run lookup should succeed")
            .expect("claimed source-date run should be present")
            .source_selection,
        manual_run.source_selection
    );
    let manual_bundle = business
        .freeze_formal_memory_source_bundle(&manual_run.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(
        selected(&manual_bundle),
        vec![1, 3],
        "manual date range and exact IDs intersect without changing target period"
    );
    assert_eq!(manual_bundle.period_key, "2026-08-28");
    FormalPrepareRequest::for_formal_memory_source_bundle(&manual_run, &manual_bundle)
        .expect("formal-memory bundle should form a valid prepare request");
    assert_eq!(
        store
            .claim_period(manual_request.clone())
            .expect("valid source-date period should be claimed")
            .run
            .run_id,
        manual_run.run_id
    );
    manual_request
        .source_selection
        .as_mut()
        .expect("manual source selection should be available to update")
        .source_ids = vec![id_three.clone()];
    assert_eq!(
        store
            .claim_period(manual_request)
            .expect_err("an unfinished period should reject a changed source selection")
            .kind(),
        XingshiFormalErrorKind::Conflict,
        "an unfinished period cannot silently reuse a different source selection"
    );
    let mut wrong_selection = manual_bundle.clone();
    wrong_selection
        .source_selection
        .as_mut()
        .expect("manual source selection should be available to update")
        .source_ids = vec![id_three.clone()];
    let wrong_selection = seal(wrong_selection);
    assert!(validate_formal_memory_bundle(&wrong_selection).is_err());
    let mut unknown = claim_request(
        "manual-unknown-id",
        FormalTaskKind::DailyEvent,
        "2026-08-27",
    );
    unknown.workspace_id = "manual-unknown-workspace".to_owned();
    unknown.source_selection = Some(FormalSourceSelection {
        source_ids: vec![
            crate::format_canonical_memory_id(now, "Asia/Hong_Kong", 999)
                .expect("test canonical memory ID should format"),
        ],
        ..Default::default()
    });
    let unknown_run = store
        .claim_period(unknown)
        .expect("valid source-date period should be claimed")
        .run;
    assert!(
        business
            .freeze_formal_memory_source_bundle(&unknown_run.run_id)
            .is_err()
    );

    // Completed weekly output is a fixture, not an implicit consumption claim.
    // A manual continuation must retain this exact journal as its update target.
    complete_source_fixture(&mut inspect, &week_run.run_id, now);
    let old_week_source_refs = (0..129)
        .map(|index| format!("old-week-source-{index:04}"))
        .collect::<Vec<_>>();
    let old_week_source_refs_json = serde_json::to_string(&old_week_source_refs)
        .expect("journal source references should serialize");
    inspect.execute("INSERT INTO yichen_xingshi.weekly_journals(workspace_id,journal_id,title,content,week_start,week_end,source_refs_json,origin_run_id,origin_step_id,revision,created_at_unix_ms,updated_at_unix_ms) VALUES($1,'2026-W35','Week','existing weekly material','2026-08-24','2026-08-30',($4::text)::jsonb,$2,'weekly-fixture',1,$3,$3)", &[&WORKSPACE, &week_run.run_id, &(now as i64), &old_week_source_refs_json]).expect("test database fixture statement should execute");
    let mut month_request = claim_request("manual-month", FormalTaskKind::DailyEvent, "2026-08-01");
    month_request.task_kind = FormalTaskKind::MonthlyJournal;
    month_request.period_key = "2026-08".to_owned();
    month_request.window_end_exclusive_unix_ms = next.window_end_exclusive_unix_ms;
    month_request.source_selection = Some(FormalSourceSelection {
        start_at: Some("2026-08-24T00:00:00".to_owned()),
        end_before: None,
        source_ids: vec!["2026-W35".to_owned()],
    });
    let month_run = store
        .claim_period(month_request)
        .expect("valid source-date period should be claimed")
        .run;
    let month_memory = business
        .freeze_formal_memory_source_bundle(&month_run.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(
        selected(&month_memory),
        vec![1, 3, 4],
        "the selected Aug 24-Sep 1 memory window includes the Aug 24 boundary, Aug 30 end, and Aug 31 record"
    );
    assert_eq!(
        month_memory
            .source_selection
            .as_ref()
            .expect("claimed formal run should preserve its source selection")
            .source_ids,
        Vec::<String>::new(),
        "journal IDs never become formal-memory IDs"
    );
    let month_keys = vec!["2026-W35".to_owned()];
    let month_bundle = business
        .freeze(HostBusinessBundleFreezeRequest {
            run_id: month_run.run_id.clone(),
            source_period_keys: month_keys.clone(),
            source_weekly_period_keys: Vec::new(),
            source_monthly_period_keys: Vec::new(),
            coverage_sha256: host_business_source_coverage_sha256(
                FormalTaskKind::MonthlyJournal,
                "2026-08",
                &month_keys,
                &[],
                &[],
            )
            .expect("host-business source coverage should hash canonically"),
            trigger_run_id: None,
            prior_month_period_key: None,
            formal_memory_source_bundle: Some(month_memory.clone()),
        })
        .expect("host-business source bundle should freeze");
    assert_eq!(month_bundle.schema_version, 2);
    assert_eq!(
        month_bundle.formal_memory_source_bundle.as_deref(),
        Some(&month_memory)
    );
    assert_eq!(
        month_bundle.target_journal_binding,
        month_memory.target_journal_binding
    );
    assert_eq!(month_bundle.journals.len(), 1);
    assert_eq!(month_bundle.journals[0].journal_id, "2026-W35");
    assert_eq!(month_bundle.journals[0].source_refs, old_week_source_refs);
    assert_eq!(month_bundle.source_selection, month_run.source_selection);
    FormalPrepareRequest::for_host_business_bundle(&month_run, &month_bundle)
        .expect("host-business bundle should form a valid prepare request");
    let mut mismatched_month_run = month_run.clone();
    mismatched_month_run.source_selection = None;
    assert!(
        FormalPrepareRequest::for_host_business_bundle(&mismatched_month_run, &month_bundle)
            .is_err()
    );
    complete_source_fixture(&mut inspect, &month_run.run_id, now);
    inspect.execute("INSERT INTO yichen_xingshi.monthly_journals(workspace_id,journal_id,title,content,last_month_plan_review,new_month_plan,month_start,month_end,source_refs_json,origin_run_id,origin_step_id,revision,created_at_unix_ms,updated_at_unix_ms) VALUES($1,'2026-08','Month','completed monthly material',NULL,NULL,'2026-08-01','2026-08-31','[]',$2,'month-fixture',1,$3,$3)", &[&WORKSPACE, &month_run.run_id, &(now as i64)]).expect("test database fixture statement should execute");
    let mut year_request = claim_request("manual-year", FormalTaskKind::DailyEvent, "2026-01-01");
    year_request.task_kind = FormalTaskKind::YearlyJournal;
    year_request.period_key = "2026".to_owned();
    year_request.window_end_exclusive_unix_ms =
        chrono::DateTime::parse_from_rfc3339("2027-01-01T00:00:00+08:00")
            .expect("fixed test timestamp should parse")
            .timestamp_millis() as u64;
    year_request.source_selection = Some(FormalSourceSelection {
        source_ids: vec!["2026-08".to_owned()],
        ..Default::default()
    });
    let year_run = store
        .claim_period(year_request)
        .expect("valid source-date period should be claimed")
        .run;
    let year_memory = business
        .freeze_formal_memory_source_bundle(&year_run.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(
        selected(&year_memory),
        vec![1, 2, 3, 4, 5],
        "the yearly memory lane freezes every concrete 2026 record regardless of lower-journal availability"
    );
    assert_eq!(
        year_memory.source_selection, None,
        "a journal-only ID selection becomes no separate filter after journal IDs are removed from the memory lane"
    );
    let year_keys = vec!["2026-08".to_owned()];
    let year_bundle = business
        .freeze(HostBusinessBundleFreezeRequest {
            run_id: year_run.run_id.clone(),
            source_period_keys: Vec::new(),
            source_weekly_period_keys: Vec::new(),
            source_monthly_period_keys: year_keys.clone(),
            coverage_sha256: host_business_source_coverage_sha256(
                FormalTaskKind::YearlyJournal,
                "2026",
                &[],
                &[],
                &year_keys,
            )
            .expect("host-business source coverage should hash canonically"),
            trigger_run_id: None,
            prior_month_period_key: None,
            formal_memory_source_bundle: Some(year_memory.clone()),
        })
        .expect("host-business source bundle should freeze");
    assert_eq!(year_bundle.schema_version, 2);
    assert_eq!(
        year_bundle.formal_memory_source_bundle.as_deref(),
        Some(&year_memory)
    );
    assert_eq!(year_bundle.journals.len(), 1);
    assert_eq!(year_bundle.journals[0].journal_id, "2026-08");
    FormalPrepareRequest::for_host_business_bundle(&year_run, &year_bundle)
        .expect("host-business bundle should form a valid prepare request");
    let mut scheduled_year = year_run.clone();
    scheduled_year.trigger_kind = "scheduled".to_owned();
    assert!(
        FormalPrepareRequest::for_host_business_bundle(&scheduled_year, &year_bundle).is_ok(),
        "scheduled yearly reflection accepts a real sparse lower-journal set"
    );
    let frozen_legacy = serde_json::to_vec(&year_bundle).expect("legacy bytes");
    let mut current_alias = claim_request("year-current-alias", FormalTaskKind::YearlyJournal, "2027");
    current_alias.window_start_unix_ms = year_run.window_start_unix_ms;
    current_alias.window_end_exclusive_unix_ms = year_run.window_end_exclusive_unix_ms;
    current_alias.source_selection = year_run.source_selection.clone();
    let reused = store.claim_period(current_alias.clone()).expect("effective annual owner is reused");
    assert_eq!(reused.disposition, crate::ClaimPeriodDisposition::Existing);
    assert_eq!(reused.run.run_id, year_run.run_id);
    assert_eq!(reused.run.period_key, "2026");
    assert_eq!(reused.run.effective_period_key().unwrap(), "2027");
    assert_eq!(serde_json::to_vec(&year_bundle).unwrap(), frozen_legacy);
    complete_source_fixture(&mut inspect, &year_run.run_id, now);
    inspect.execute("INSERT INTO yichen_xingshi.yearly_journals(workspace_id,journal_id,title,content,year_start,year_end,source_refs_json,origin_run_id,origin_step_id,revision,created_at_unix_ms,updated_at_unix_ms) VALUES($1,'2026','Legacy year','original legacy result','2026-01-01','2026-12-31','[]',$2,'year-fixture',1,$3,$3)",
        &[&WORKSPACE, &year_run.run_id, &(now as i64)]).expect("legacy result fixture");
    assert_eq!(store.claim_period(current_alias.clone()).unwrap_err().diagnostic_code(), "xingshi.manual.period_completed");
    current_alias.trigger_kind = "scheduled".to_owned();
    current_alias.source_selection = None;
    let settled = store.claim_period(current_alias).expect("scheduled closure reuses completed manual year");
    assert_eq!(settled.run.run_id, year_run.run_id);
    assert_eq!(inspect.query_one("SELECT content, revision FROM yichen_xingshi.yearly_journals WHERE workspace_id=$1 AND journal_id='2026'",
        &[&WORKSPACE]).unwrap().get::<_, String>("content"), "original legacy result");
    let mut new_year = claim_request("year-current-empty", FormalTaskKind::YearlyJournal, "2028");
    let window = yearly_journal_source_window("2028", "Asia/Hong_Kong", YearlyJournalPeriodBasis::TargetYear).unwrap();
    new_year.window_start_unix_ms = window.0;
    new_year.window_end_exclusive_unix_ms = window.1;
    new_year.trigger_kind = "scheduled".to_owned();
    let new_run = store.claim_period(new_year).expect("next annual target is free").run;
    let new_memory = business.freeze_formal_memory_source_bundle(&new_run.run_id).expect("new annual source");
    assert_eq!(new_memory.schema_version, 4);
    assert!(new_memory.organizer_input_manifest.members.is_empty());
    let new_bundle = business.freeze(HostBusinessBundleFreezeRequest {
        run_id: new_run.run_id.clone(), source_period_keys: vec![], source_weekly_period_keys: vec![], source_monthly_period_keys: vec![],
        coverage_sha256: host_business_source_coverage_sha256_for_version(2, FormalTaskKind::YearlyJournal, "2028", &[], &[], &[]).unwrap(),
        trigger_run_id: None, prior_month_period_key: None, formal_memory_source_bundle: Some(new_memory),
    }).expect("new empty annual bundle");
    assert_eq!(new_bundle.schema_version, 3);
    assert_eq!(new_bundle.target_journal_binding.journal_id, "2028");
    assert!(new_bundle.prior_month_period_key.is_none(),
        "an annual journal does not inherit monthly predecessor requirements");
    FormalPrepareRequest::for_host_business_bundle(&new_run, &new_bundle).expect("new annual prepare");
    for source in [&week_run.run_id, &month_run.run_id] {
        let completed = store.get_run(source).unwrap().expect("completed fixture");
        assert!(matches!(completed.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop));
        let mut scheduled = claim_request(&format!("scheduled-after-{source}"), completed.task_kind, &completed.period_key);
        scheduled.trigger_kind = "scheduled".to_owned();
        let result = store.claim_period(scheduled).expect("completed manual period stays locked");
        assert_eq!(result.disposition, crate::ClaimPeriodDisposition::Existing);
        assert_eq!(result.run.run_id, completed.run_id);
    }
    let mut continuation_request = claim_request(
        "manual-week-continuation",
        FormalTaskKind::WeeklyJournal,
        "2026-W35",
    );
    // This tests the explicit maintenance generation, not a locked ordinary button.
    continuation_request.supersession_kind = Some(FormalRunSupersessionKind::ManualRerun);
    continuation_request.supersedes_run_id = Some(week_run.run_id.clone());
    continuation_request.source_selection = Some(FormalSourceSelection {
        start_at: Some("2026-08-24T00:00:00+08:00".to_owned()),
        end_before: Some("2026-08-25T00:00:00+08:00".to_owned()),
        source_ids: vec![id_three],
    });
    let continuation = store
        .claim_period(continuation_request)
        .expect("valid source-date period should be claimed")
        .run;
    assert_eq!(continuation.generation, 2);
    let continued = business
        .freeze_formal_memory_source_bundle(&continuation.run_id)
        .expect("formal-memory source bundle should freeze");
    assert_eq!(selected(&continued), vec![3]);
    assert_eq!(
        continued
            .target_journal_binding
            .snapshot
            .as_ref()
            .expect("existing journal snapshot should be present")
            .content,
        "existing weekly material"
    );
    assert_eq!(
        continued
            .target_journal_binding
            .snapshot
            .as_ref()
            .expect("existing journal snapshot should be present")
            .source_refs,
        old_week_source_refs
    );
    let reading_view = RestrictedReadingViewReceipt {
        schema_version: 2,
        projection_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
        input_ref: "input".to_owned(),
        input_sha256: "a".repeat(64),
        projection_ref: "p0".to_owned(),
        projection_sha256: "b".repeat(64),
        fragment_max_bytes: MAX_FORMAL_FRAGMENT_BYTES,
        batches: Vec::new(),
        allowed_source_refs: vec!["new-week-source".to_owned()],
        total_chars: 0,
        non_tool_chars: 0,
        tool_chars: 0,
        tool_activity_present: false,
        tool_chain_count: 0,
        suppressed_chain_count: 0,
        tool_record_count: 0,
        suppressed_tool_record_count: 0,
        tool_ratio_micros: 0,
        target_ratio_micros: P0_TOOL_RATIO_TARGET_MICROS,
        hard_limit_ratio_micros: P0_TOOL_RATIO_HARD_LIMIT_MICROS,
        receipt_sha256: "c".repeat(64),
    };
    let manifest = SidecarManifestReceipt {
        schema_version: 3,
        run_id: continuation.run_id.clone(),
        period_key: "2026-W35".to_owned(),
        source_fingerprint_sha256: continued.source_fingerprint_sha256.clone(),
        target_journal_binding: continued.target_journal_binding.clone(),
        manifest_ref: "manifest".to_owned(),
        manifest_sha256: "d".repeat(64),
        reading_view,
        receipt_sha256: "e".repeat(64),
    };
    let binding = FormalSourceBindingReceipt::FormalMemoryBundle {
        bundle: Box::new(continued),
        manifest: Box::new(manifest),
    };
    let expected_allowed_refs = old_week_source_refs
        .iter()
        .cloned()
        .chain(["new-week-source".to_owned()])
        .collect::<BTreeSet<_>>();
    assert_eq!(
        binding.allowed_source_refs(),
        expected_allowed_refs,
        "only the trusted target snapshot contributes prior provenance"
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_run_input_consumptions",
                &[]
            )
            .expect("test database query should return a row")
            .get::<_, i64>(0),
        1,
        "manual freezing and existing journal updates do not invent consumption"
    );

    drop(inspect);
    drop(business);
    drop(store);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("test PostgreSQL cluster should stop cleanly");
    std::fs::remove_dir_all(root).expect("temporary test root should be removed");
}

#[test]
fn manual_source_selection_bounds_and_journal_predecessors() {
    let (start, end) = weekly_window_for_timezone("2026-W35", "Asia/Hong_Kong")
        .expect("weekly source window should be valid in its timezone");
    assert_eq!(
        FormalSourceSelection::default()
            .normalized(FormalTaskKind::WeeklyJournal, "Asia/Hong_Kong", start, end)
            .expect("manual source selection should normalize"),
        None
    );
    let mut selection = FormalSourceSelection {
        start_at: Some("2026-08-23T00:00:00".to_owned()),
        end_before: None,
        source_ids: Vec::new(),
    };
    assert!(
        selection
            .normalized(FormalTaskKind::WeeklyJournal, "Asia/Hong_Kong", start, end)
            .is_err()
    );
    // The week ending on August 31 belongs to August despite its next-Monday close.
    selection.start_at = Some("2025-08-01T00:00:00.000Z".to_owned());
    selection.end_before = Some("2025-09-01T00:00:00.000Z".to_owned());
    assert!(
        selection
            .matches_journal_source(FormalTaskKind::WeeklyJournal, "2025-W35", "UTC")
            .expect("journal-source period should parse for the test timezone")
    );
    assert!(
        !selection
            .matches_journal_source(FormalTaskKind::WeeklyJournal, "2025-W36", "UTC")
            .expect("journal-source period should parse for the test timezone")
    );
    selection.source_ids = vec!["2025-08".to_owned()];
    assert!(
        selection
            .matches_journal_source(FormalTaskKind::MonthlyJournal, "2025-08", "UTC")
            .expect("journal-source period should parse for the test timezone")
    );
    assert!(
        !selection
            .matches_journal_source(FormalTaskKind::WeeklyJournal, "2025-W35", "UTC")
            .expect("journal-source period should parse for the test timezone")
    );
    assert_eq!(
        serde_json::to_value(FormalSourceSelection::default())
            .expect("default source selection should serialize"),
        json!({"source_ids": []})
    );
    let sparse_months = vec!["2026-02".to_owned(), "2026-08".to_owned()];
    assert!(validate_yearly_source_periods("2026", &sparse_months));
}
