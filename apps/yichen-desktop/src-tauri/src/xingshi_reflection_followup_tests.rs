use super::*;
use std::cell::{Cell, RefCell};
use yichen_contracts::{JobStepReplayPolicy, JobStepState};

fn completed_run_fixture() -> FormalRunRecord {
    let mut run = super::tests::test_run();
    run.task_kind = FormalTaskKind::DailyCognitionAndTemporaryKnowledge;
    run.status = FormalRunStatus::CompletedNoop;
    run
}

fn failed_tail_fixture() -> JobRecord {
    let run = completed_run_fixture();
    let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace");
    let mut job = yichen_xingshi_runtime::build_formal_job(&run, trace.clone(), "followup-owner")
        .expect("original daily job");
    let error = formal_failure_envelope(&trace,
        &FormalExecutionFailure::sidecar("notebook.reflection_failed".to_owned(), false, None));
    job.state = JobState::Failed;
    job.error = Some(error.clone());
    for step in &mut job.steps {
        step.state = JobStepState::Succeeded;
        step.attempt = 1;
        step.started_at_unix_ms = Some(1);
        step.finished_at_unix_ms = Some(2);
    }
    let last = job.steps.last_mut().expect("finalize tail");
    last.state = JobStepState::Failed;
    last.error = Some(error);
    job
}

#[test]
fn cognition_followup_order_persists_success_before_a_non_database_failure() {
    for code in ["notebook.reflection_failed", "xingshi.formal_reflection_governance_invalid",
        "xingshi.formal_artifact_store_unavailable"] {
        let saved = Cell::new(false);
        let order = RefCell::new(Vec::new());
        let failure = finalize_before_followup(
            || { order.borrow_mut().push("finalize"); saved.set(true); Ok(()) },
            || {
                assert!(saved.get());
                order.borrow_mut().push("followup");
                Err(FormalExecutionFailure::failed(code))
            },
        ).expect_err("tail failure is separately returned to the queue");
        assert!(saved.get(), "tail failure never rolls back completed cognition");
        assert_eq!(*order.borrow(), ["finalize", "followup"]);
        assert_eq!(failure.code, code);
    }
}

#[test]
fn cognition_followup_does_not_run_when_finalize_failed() {
    let called = Cell::new(false);
    let failure = finalize_before_followup(
        || Err(FormalExecutionFailure::failed("xingshi.formal_finalize_failed")),
        || { called.set(true); Ok(()) },
    ).expect_err("database completion is required first");
    assert!(!called.get());
    assert_eq!(failure.code, "xingshi.formal_finalize_failed");
}

#[test]
fn cognition_followup_retry_requires_only_the_original_failed_final_tail() {
    let job = failed_tail_fixture();
    assert!(cognition_followup_job_retryable(&job));
    for state in [JobState::Running, JobState::Queued, JobState::Succeeded, JobState::Cancelled] {
        let mut other = job.clone(); other.state = state;
        assert!(!cognition_followup_job_retryable(&other));
    }
    let mut other = job.clone();
    other.steps[2].state = JobStepState::Failed;
    assert!(!cognition_followup_job_retryable(&other), "cannot repeat cognition");
    other = job.clone();
    other.steps[4].attempt = 100;
    assert!(!cognition_followup_job_retryable(&other));
    other = job.clone();
    other.steps[4].replay_policy = JobStepReplayPolicy::NonReplayable;
    assert!(!cognition_followup_job_retryable(&other));
    other = job;
    other.error.as_mut().expect("error").retryability = Retryability::Never;
    assert!(!cognition_followup_job_retryable(&other));
}

#[test]
fn cognition_followup_cancel_preserves_completed_but_cancels_unfinished_cognition() {
    let mut run = completed_run_fixture();
    cancel_unfinished_cognition_run(&run, || panic!("completed database run must not be cancelled"))
        .expect("only the tail is stopped");
    run.status = FormalRunStatus::Running;
    let called = Cell::new(false);
    cancel_unfinished_cognition_run(&run, || { called.set(true); Ok(()) }).expect("normal cancellation");
    assert!(called.get());
}

#[test]
fn cognition_followup_completion_notice_waits_for_the_whole_queue() {
    let run = completed_run_fixture();
    let mut job = failed_tail_fixture();
    for state in [JobState::Running, JobState::Queued, JobState::Paused, JobState::Failed, JobState::Cancelled] {
        job.state = state;
        assert!(!formal_chain_completion_ready(&run, &job, true));
    }
    job.state = JobState::Succeeded;
    assert!(!formal_chain_completion_ready(&run, &job, false));
    assert!(formal_chain_completion_ready(&run, &job, true));
}

#[test]
fn cognition_followup_terminal_boundary_preserves_receipt_and_tracks_tail_for_retry() {
    let run = completed_run_fixture();
    let mut job = failed_tail_fixture();
    job.updated_at_unix_ms = job.updated_at_unix_ms.max(3);
    let receipt = yichen_xingshi_runtime::FormalRunReceipt {
        receipt_id: "original-cognition-receipt".to_owned(), run_id: run.run_id.clone(), status: run.status,
        barrier_summary: json!({}), commit_ids: vec!["original-commit".to_owned()],
        result: json!({"status":run.status}), result_sha256: "c".repeat(64), completed_at_unix_ms: 2,
    };
    let watermark = json!({"state":"available"});
    let make = |job: &JobRecord| crate::xingshi_task_boundary::task_boundary_committed_task_tail(
        &run, "followup-owner", "workspace", &receipt, job, "committed cognition retained", &watermark,
    );
    let first = make(&job).expect("failed tail carries original committed receipt");
    assert_eq!(first.data["state"], "completed_noop");
    assert_eq!(first.data["task_outcome"], "failed");
    assert_eq!(first.data["receipt_id"], receipt.receipt_id);
    assert_eq!(first.data["commit_ids"], json!(receipt.commit_ids));
    assert_eq!(first.notice_id, make(&job).unwrap().notice_id);
    job.revision += 1;
    assert_ne!(first.notice_id, make(&job).unwrap().notice_id, "distinct retry outcomes must not be erased");
    let mut foreign = job.clone(); foreign.workspace_id = "foreign".to_owned();
    assert!(make(&foreign).is_err());
    foreign = job; foreign.steps[2].state = JobStepState::Failed;
    assert!(make(&foreign).is_err(), "only the already committed final tail is eligible");
}

#[cfg(windows)]
fn prepare_pg_cognition_tail(
    store: &PostgresXingshiFormalStore, queue: &PostgresJobQueue,
    business: &yichen_xingshi_runtime::PostgresHostBusinessBundleService,
    workspace: &str, suffix: &str, now: u64,
) -> (FormalRunRecord, FormalExecutionLeaseFence, TraceContext) {
    use yichen_xingshi_runtime::{RestrictedReadingViewReceipt, SidecarManifestReceipt,
        MAX_FORMAL_FRAGMENT_BYTES, P0_TOOL_RATIO_TARGET_MICROS, P0_TOOL_RATIO_HARD_LIMIT_MICROS,
        restricted_reading_view_receipt_sha256, sidecar_manifest_receipt_sha256};
    store.upsert_settings(UpsertFormalSettingsRequest {
        workspace_id: workspace.to_owned(), enabled: true, timezone_name: "UTC".to_owned(),
        binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
        expected_revision: None, now_unix_ms: now,
    }).expect("isolated settings");
    let request = ClaimPeriodRequest {
        run_id: format!("followup-run-{suffix}"), job_id: format!("followup-job-{suffix}"),
        workspace_id: workspace.to_owned(), task_kind: FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
        period_key: "2026-08-01".to_owned(), trigger_kind: "manual".to_owned(), timezone_name: "UTC".to_owned(),
        window_start_unix_ms: rfc3339_to_utc_ms("2026-08-01T00:00:00Z").expect("day start"),
        window_end_exclusive_unix_ms: rfc3339_to_utc_ms("2026-08-02T00:00:00Z").expect("day end"),
        graph_id: "synthetic-followup".to_owned(), graph_hash: "a".repeat(64), binding_version: 1,
        prompt_bundle_hash: "b".repeat(64), output_contract_version: 1,
        route: json!({"kind":"model","channel_id":"synthetic","model_id":"fixture","generation":1}),
        supersession_kind: None, supersedes_run_id: None, source_fingerprint_sha256: None,
        source_selection: None, now_unix_ms: now,
    };
    let run = store.claim_period(request.clone()).expect("claim actual daily run").run;
    let trace = TraceContext::root(sha256_bytes(suffix.as_bytes())[..32].to_owned(), "b".repeat(16))
        .expect("trace");
    enqueue_formal_job(queue, &run, trace.clone(), "followup-owner", now).expect("enqueue original job");
    let limits = JobQueueLimits { max_concurrent: 1, lease_duration_ms: 600_000 };
    let mut source_hash = "c".repeat(64);
    let mut projection_ref = String::new();
    for (ordinal, kind) in [FormalStepKind::Preflight, FormalStepKind::SourceManifest,
        FormalStepKind::DailyCognitionAndTemporaryKnowledge, FormalStepKind::ContributionCommit,
        FormalStepKind::Finalize].into_iter().enumerate() {
        let at = now + ordinal as u64 * 10 + 1;
        let leased = queue.claim("followup-worker", at, &limits).expect("claim queue step").expect("lease");
        let step = leased.job.steps.iter().find(|step| Some(&step.step_id) == leased.job.current_step_id.as_ref())
            .expect("current queue step");
        let fence = FormalExecutionLeaseFence { job_id: run.job_id.clone(), worker_id: "followup-worker".to_owned(),
            step_id: step.step_id.clone(), step_kind: kind, attempt: step.attempt };
        let input_hash = source_hash.clone();
        store.start_step_fenced(StartStepRequest { run_id: run.run_id.clone(), step_id: step.step_id.clone(),
            step_kind: kind, attempt: step.attempt, input_sha256: input_hash.clone(),
            input_artifact_refs: if kind == FormalStepKind::DailyCognitionAndTemporaryKnowledge { vec![projection_ref.clone()] } else { vec![] },
            now_unix_ms: at }, &fence).expect("start actual formal step");
        if kind == FormalStepKind::Finalize {
            return (run, fence, trace);
        }
        if kind == FormalStepKind::SourceManifest {
            let bundle = business.freeze_formal_memory_source_bundle(&run.run_id).expect("freeze actual empty source");
            let manifest_ref = format!("followup-manifest-{suffix}");
            let manifest_hash = sha256_bytes(manifest_ref.as_bytes());
            projection_ref = format!("followup-view-{suffix}");
            source_hash = sha256_bytes(projection_ref.as_bytes());
            let mut view = RestrictedReadingViewReceipt {
                schema_version: 2, projection_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
                input_ref: manifest_ref.clone(), input_sha256: manifest_hash.clone(),
                projection_ref: projection_ref.clone(), projection_sha256: source_hash.clone(),
                fragment_max_bytes: MAX_FORMAL_FRAGMENT_BYTES, batches: vec![], allowed_source_refs: vec![],
                total_chars: 0, non_tool_chars: 0, tool_chars: 0, tool_activity_present: false,
                tool_chain_count: 0, suppressed_chain_count: 0, tool_record_count: 0,
                suppressed_tool_record_count: 0, tool_ratio_micros: 0,
                target_ratio_micros: P0_TOOL_RATIO_TARGET_MICROS, hard_limit_ratio_micros: P0_TOOL_RATIO_HARD_LIMIT_MICROS,
                receipt_sha256: String::new(),
            };
            view.receipt_sha256 = restricted_reading_view_receipt_sha256(&view).expect("view receipt");
            let mut manifest = SidecarManifestReceipt { schema_version: 1, run_id: run.run_id.clone(),
                period_key: run.period_key.clone(), source_fingerprint_sha256: bundle.source_fingerprint_sha256.clone(),
                target_journal_binding: bundle.target_journal_binding.clone(), manifest_ref,
                manifest_sha256: manifest_hash, reading_view: view, receipt_sha256: String::new() };
            manifest.receipt_sha256 = sidecar_manifest_receipt_sha256(&manifest).expect("manifest receipt");
            store.bind_formal_source_fenced(BindFormalSourceRequest {
                run_id: run.run_id.clone(), expected_run_revision: store.get_run(&run.run_id).expect("run").expect("run").revision,
                source: FormalSourceBindingReceipt::FormalMemoryBundle { bundle: Box::new(bundle), manifest: Box::new(manifest) },
                now_unix_ms: at + 1 }, &fence).expect("bind signed frozen source");
            store.record_barrier_fenced(RecordBarrierRequest { run_id: run.run_id.clone(), barrier_id: "source-frozen".to_owned(),
                barrier_kind: FormalBarrierKind::SourceFrozen, status: BarrierStatus::Satisfied,
                evidence: json!({"source_manifest_sha256":source_hash}), now_unix_ms: at + 2 }, &fence).expect("source barrier");
        }
        if kind == FormalStepKind::ContributionCommit {
            for (id, barrier_kind) in [("proposal-validated", FormalBarrierKind::ProposalValidated),
                ("commit-applied", FormalBarrierKind::CommitApplied)] {
                store.record_barrier_fenced(RecordBarrierRequest { run_id: run.run_id.clone(), barrier_id: id.to_owned(),
                    barrier_kind, status: BarrierStatus::Satisfied, evidence: json!({"proposal_count":0,"noop":true}),
                    now_unix_ms: at + 2 }, &fence).expect("actual no-change commit barriers");
            }
        }
        store.finish_step_fenced(FinishStepRequest { run_id: run.run_id.clone(), step_id: step.step_id.clone(), attempt: step.attempt,
            input_sha256: input_hash, status: if kind == FormalStepKind::ContributionCommit { FormalStepStatus::CompletedNoop } else { FormalStepStatus::Completed },
            output_sha256: Some(source_hash.clone()), output_artifact_ref: Some(format!("synthetic-artifact-{suffix}-{ordinal}")),
            beichen_run_id: None, error_code: None, now_unix_ms: at + 3 }, &fence).expect("finish actual formal step");
        queue.complete_step(&run.job_id, "followup-worker", at + 4,
            TaskProgress::new(ordinal as u64 + 1, Some(5), None).expect("progress")).expect("settle queue prefix");
    }
    unreachable!("finalize lease is returned above")
}

#[test]
#[cfg(windows)]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; isolated synthetic PG cluster, no model or existing product data"]
fn cognition_followup_post_finalize_fail_retry_and_cancel_preserve_postgres_completion() {
    use std::time::{SystemTime, UNIX_EPOCH};
    use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
        PostgresProcessManager, WorkspaceDatabaseKey};
    use yichen_xingshi_runtime::{beichen_governance_migration_set, xingshi_formal_migration_set};
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.tmp");
    fs::create_dir_all(&base).expect("fixture base");
    let base = base.canonicalize().expect("canonical fixture base");
    let root = base.join(format!("cognition-followup-{}-{nonce}", std::process::id()));
    fs::create_dir(&root).expect("unique isolated fixture");
    let credential = BootstrapCredential::from_secret("c".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster")).expect("initializer")
        .initialize(&credential).expect("initialize isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().expect("catalog");
        let key = WorkspaceDatabaseKey::new("9".repeat(32)).expect("synthetic database key");
        let target = DatabaseTarget::workspace(&key);
        catalog.ensure_workspace_database(&key).expect("synthetic database");
        catalog.apply_migrations(&target, &yichen_jobs::job_migration_set().expect("jobs")).expect("job migrations");
        catalog.apply_migrations(&target, &xingshi_formal_migration_set().expect("formal")).expect("formal migrations");
        catalog.apply_migrations(&target, &beichen_governance_migration_set().expect("governance")).expect("governance migrations");
        let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store client"));
        let queue = PostgresJobQueue::new(catalog.connect(&target).expect("queue client"));
        let business = yichen_xingshi_runtime::PostgresHostBusinessBundleService::new(
            catalog.connect(&target).expect("business source client"));
        let mut inspect = catalog.connect(&target).expect("inspection client");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as u64;
        let (run, fence, trace) = prepare_pg_cognition_tail(&store, &queue, &business, "followup-workspace", "retry", now);
        inspect.execute("INSERT INTO yichen_xingshi.cognition_records
            (workspace_id,cognition_id,content,revision,created_at_unix_ms,updated_at_unix_ms,source_refs_json)
            VALUES ($1,'kept-cognition','Previously saved durable cognition',1,$2,$2,'[\"synthetic-source\"]')",
            &[&run.workspace_id, &(now as i64)]).expect("synthetic existing content");
        let order = RefCell::new(Vec::new());
        let failure = finalize_before_followup(|| {
            store.finalize_run_fenced(&run.run_id, FormalRunStatus::CompletedNoop,
                json!({"schema_version":1,"run_id":run.run_id,"status":"completed_noop"}), &fence, now + 50)
                .expect("actual PG cognition completion");
            order.borrow_mut().push("finalize"); Ok(())
        }, || {
            let (completed, running, receipt) = store.get_run_completion(&run.workspace_id, "followup-owner", &run.run_id)
                .expect("authoritative completion").expect("run");
            assert!(completed_cognition_run(&completed));
            assert!(receipt.is_some()); assert_eq!(running.state, JobState::Running);
            let binding = store.get_source_binding(&run.run_id).expect("saved frozen source read").expect("binding");
            let material = formal_source_material(&completed, &binding).expect("original source remains usable after completion");
            assert_eq!(Some(material.projection_sha256.as_str()), completed.source_manifest_sha256.as_deref());
            assert!(!formal_chain_completion_ready(&completed, &running, true));
            order.borrow_mut().push("followup");
            Err(FormalExecutionFailure::sidecar("notebook.reflection_failed".to_owned(), true, Some(1_000)))
        }).expect_err("injected non-database tail failure");
        assert_eq!(*order.borrow(), ["finalize", "followup"]);
        let before = store.get_run_completion(&run.workspace_id, "followup-owner", &run.run_id)
            .expect("completion before retries").expect("run");
        let busy_request = ClaimPeriodRequest { run_id: "must-not-rerun".to_owned(), job_id: "must-not-rerun-job".to_owned(),
            workspace_id: run.workspace_id.clone(), task_kind: run.task_kind, period_key: run.period_key.clone(),
            trigger_kind: "manual".to_owned(), timezone_name: run.timezone_name.clone(),
            window_start_unix_ms: run.window_start_unix_ms, window_end_exclusive_unix_ms: run.window_end_exclusive_unix_ms,
            graph_id: run.graph_id.clone(), graph_hash: run.graph_hash.clone(), binding_version: run.binding_version,
            prompt_bundle_hash: run.prompt_bundle_hash.clone(), output_contract_version: run.output_contract_version,
            route: run.route.clone(), supersession_kind: None, supersedes_run_id: None,
            source_fingerprint_sha256: None, source_selection: None, now_unix_ms: now + 22 * 3_600_000 + 1_000 };
        assert_eq!(store.claim_period(busy_request).expect_err("same-period tail remains busy after 22h").diagnostic_code(), "xingshi.manual.in_flight");
        let recovered = queue.recover_startup(now + 51).expect("simulate host restart after durable cognition completion");
        assert_eq!(recovered.requeued, 1);
        let limits = JobQueueLimits { max_concurrent: 1, lease_duration_ms: 600_000 };
        let restarted = queue.claim("followup-worker", now + 52, &limits).expect("restarted lease").expect("restarted tail");
        assert_eq!(restarted.job.current_step_id.as_deref(), Some("05-finalize"));
        assert_eq!(restarted.job.steps[..4], before.1.steps[..4]);
        let waiting = queue.fail_step(&run.job_id, "followup-worker", now + 53,
            formal_failure_envelope(&trace, &failure), Some(now + 1_051)).expect("queue schedules its existing retry");
        assert_eq!(waiting.state, JobState::Queued);
        let retry = queue.claim("followup-worker", now + 1_052, &limits).expect("retry lease").expect("retry");
        assert_eq!(retry.job.current_step_id.as_deref(), Some("05-finalize"));
        let failed = queue.fail_step(&run.job_id, "followup-worker", now + 1_053,
            formal_failure_envelope(&trace, &FormalExecutionFailure::failed("xingshi.formal_reflection_governance_invalid")), None)
            .expect("only the original tail fails");
        assert!(cognition_followup_job_retryable(&failed));
        let mut observation = super::manual::manual_observation_transaction(&mut inspect).expect("actual passive observation transaction");
        let observed = super::manual::observe_manual_run_row(&mut observation, &run.run_id, &run.workspace_id)
            .expect("actual production followup metadata query");
        observation.commit().expect("finish passive observation");
        assert_eq!(observed.get::<_, Option<String>>("phase").as_deref(), Some("xingshi.formal.finalize"));
        assert_eq!(observed.get::<_, Option<String>>("phase_state").as_deref(), Some("failed"));
        assert_eq!(observed.get::<_, Option<Value>>("phase_attempt").and_then(|value| value.as_u64()),
            Some(u64::from(failed.steps[4].attempt)));
        assert_eq!(observed.get::<_, Option<Value>>("phase_max_attempts").and_then(|value| value.as_u64()),
            Some(u64::from(failed.steps[4].max_attempts)));
        assert_eq!(observed.get::<_, Option<String>>("error_cause_code"),
            failed.error.as_ref().and_then(|error| error.cause_code.clone()));
        assert_eq!(observed.get::<_, Option<String>>("receipt_status").as_deref(), Some("completed_noop"));
        assert_eq!(observed.get::<_, Option<bool>>("followup_replayable"), Some(true));
        assert!(!store.reconcile_terminal_job_failure(&run.workspace_id, &run.run_id, failed.revision, now + 1_054)
            .expect("terminal queue failure cannot change completed cognition"));
        assert!(queue.retry_failed_xingshi_formal(&run.job_id, failed.revision - 1, now + 1_055).is_err());
        let queued = queue.retry_failed_xingshi_formal(&run.job_id, failed.revision, now + 1_056).expect("explicit tail-only CAS retry");
        assert_eq!(queued.steps[..4], failed.steps[..4]);
        let last = queue.claim("followup-worker", now + 1_057, &limits).expect("tail lease").expect("tail");
        assert_eq!(last.job.current_step_id.as_deref(), Some("05-finalize"));
        finalize_before_followup(|| Ok(()), || Ok(())).expect("replay executes only the saved tail, not finalize publication");
        let done = queue.complete_step(&run.job_id, "followup-worker", now + 1_058,
            TaskProgress::new(5, Some(5), None).expect("progress")).expect("full chain ends");
        let after = store.get_run_completion(&run.workspace_id, "followup-owner", &run.run_id).expect("completion after retry").expect("run");
        assert_eq!(before.0, after.0); assert_eq!(before.2, after.2);
        assert!(formal_chain_completion_ready(&after.0, &done, true));
        assert_eq!(inspect.query_one("SELECT content FROM yichen_xingshi.cognition_records WHERE workspace_id=$1", &[&run.workspace_id])
            .expect("saved content remains").get::<_, String>(0), "Previously saved durable cognition");
        assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_run_source_activations WHERE run_id=$1", &[&run.run_id])
            .expect("source progress is not reactivated").get::<_, i64>(0), 1);
        let (cancelled_run, cancel_fence, _) = prepare_pg_cognition_tail(&store, &queue, &business, "followup-cancel-workspace", "cancel", now + 2_000);
        store.finalize_run_fenced(&cancelled_run.run_id, FormalRunStatus::CompletedNoop,
            json!({"run_id":cancelled_run.run_id,"status":"completed_noop"}), &cancel_fence, now + 2_050).expect("save before cancel");
        let before_cancel = store.get_run_completion(&cancelled_run.workspace_id, "followup-owner", &cancelled_run.run_id)
            .expect("saved cancellation target").expect("run");
        queue.request_cancel(&cancelled_run.job_id, before_cancel.1.revision, JobCancellation { requested_by: "followup-owner".to_owned(),
            requested_at_unix_ms: now + 2_051, reason_key: Some("xingshi.formal.cancel.user".to_owned()) }, now + 2_051).expect("cancel only tail queue");
        assert!(queue.with_owned_lease_fence(&cancelled_run.job_id, "followup-worker", "05-finalize", cancel_fence.attempt,
            now + 2_052, || panic!("business write cannot pass cancel request")).is_err());
        assert!(queue.with_owned_recovery_checkpoint_fence(&cancelled_run.job_id, "followup-worker", "05-finalize", cancel_fence.attempt + 1,
            now + 2_052, || panic!("wrong attempt cannot write recovery")).is_err());
        let recovered_identity = queue.with_owned_recovery_checkpoint_fence(&cancelled_run.job_id, "followup-worker", "05-finalize", cancel_fence.attempt,
            now + 2_052, || "original-returned-ticket").expect("only original lease may save recovery identity during cancel");
        assert_eq!(recovered_identity, "original-returned-ticket");
        let cancelled = queue.complete_step_preserving_cancellation(&cancelled_run.job_id, "followup-worker", now + 2_053,
            TaskProgress::new(5, Some(5), None).expect("progress")).expect("atomic completion cannot lose accepted cancellation");
        assert_eq!(cancelled.state, JobState::Cancelled);
        cancel_unfinished_cognition_run(&before_cancel.0, || panic!("production cancel guard must not cancel completed DB run"))
            .expect("cognition cancellation isolation");
        let after_cancel = store.get_run_completion(&cancelled_run.workspace_id, "followup-owner", &cancelled_run.run_id)
            .expect("completion after cancel").expect("run");
        assert_eq!(before_cancel.0, after_cancel.0); assert_eq!(before_cancel.2, after_cancel.2);
        assert!(!formal_chain_completion_ready(&after_cancel.0, &cancelled, true));
        let receipt = after_cancel.2.as_ref().expect("preserved cognition receipt");
        let boundary = crate::xingshi_task_boundary::task_boundary_committed_task_tail(
            &after_cancel.0, "followup-owner", "personal-workspace", receipt, &cancelled,
            "tail cancelled; committed cognition retained", &json!({"state":"available"}),
        ).expect("truthful cancelled tail end");
        assert_eq!(boundary.data["state"], "completed_noop");
        assert_eq!(boundary.data["task_outcome"], "cancelled");
        assert_eq!(boundary.data["receipt_id"], receipt.receipt_id);
        assert_eq!(boundary.data["terminal_queue_revision"], cancelled.revision);
    }));
    manager.stop(yichen_runtime::StopReason::UserRequest).expect("stop isolated PostgreSQL even after assertion failure");
    if let Err(payload) = outcome { std::panic::resume_unwind(payload); }
    let checked = root.canonicalize().expect("cleanup fixture path");
    assert!(checked.starts_with(&base) && checked != base);
    fs::remove_dir_all(checked).expect("remove only isolated successful fixture");
}
