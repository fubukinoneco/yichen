use super::super::tests::{retry_submit_request_fixture, running_ticket_for_request, test_run};
use super::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    LegacyLost,
    LegacyKnown,
    LegacyPausedLost,
    LegacyPausedKnown,
    LegacyStale,
    LegacyWrongScope,
    LegacyCancelled,
    BadTarget,
    BeforeAdmission,
    LostReply,
    FailedCheckpoint,
    DamagedCheckpoint,
    Exhausted,
    SavedTicket,
}

impl Case {
    fn legacy(self) -> bool {
        matches!(
            self,
            Self::LegacyLost
                | Self::LegacyKnown
                | Self::LegacyPausedLost
                | Self::LegacyPausedKnown
                | Self::LegacyStale
                | Self::LegacyWrongScope
                | Self::LegacyCancelled
                | Self::BadTarget
        )
    }

    fn paused(self) -> bool {
        matches!(self, Self::LegacyPausedLost | Self::LegacyPausedKnown)
    }
}

struct DispatchProbe {
    case: Case,
    run: FormalRunRecord,
    store: PostgresXingshiFormalStore,
    control: PostgresJobQueue,
    artifacts: FormalHostArtifactStore,
    sends: AtomicU64,
    completed: AtomicBool,
}

fn retry(context: &JobExecutionContext) -> JobStepOutcome {
    JobStepOutcome::Failed {
        error: ErrorEnvelope::new(
            "xingshi.formal_sidecar_timeout",
            ErrorCategory::TemporarilyUnavailable,
            "error.xingshi.formal_sidecar_timeout",
            Retryability::Automatic,
            ErrorSeverity::Warning,
            context.job().trace.trace_id.clone(),
        )
        .expect("retry envelope"),
        retry_after_ms: Some(0),
    }
}

impl JobStepHandler for DispatchProbe {
    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        let attempt = context.step().attempt;
        let key = context.step().step_id.clone();
        let mut request = retry_submit_request_fixture(attempt);
        request.run_id = self.run.run_id.clone();
        request.job_id = self.run.job_id.clone();
        request.workspace_id = self.run.workspace_id.clone();
        request.timezone_name = self.run.timezone_name.clone();
        request.source_fingerprint_sha256 = self
            .run
            .source_fingerprint_sha256
            .clone()
            .expect("source scope");
        assert_eq!(request.step_id, key);
        let mut ticket = running_ticket_for_request(
            &request,
            formal_submit_recovery_binding_sha256(&request).expect("binding"),
            canonical_value_sha256(
                &serde_json::to_value(&request.target_journal_binding).expect("serialize fixture"),
            )
            .expect("journal"),
        );
        ticket.job_ref.attempt = attempt;
        if self.case.legacy() && context.worker_id() == "original-worker" {
            self.sends.fetch_add(1, Ordering::SeqCst);
            if !matches!(
                self.case,
                Case::LegacyLost | Case::LegacyPausedLost | Case::LegacyCancelled
            ) {
                if self.case == Case::LegacyWrongScope {
                    ticket.job_ref.run_id = "different-run".to_owned();
                }
                let mut checkpoint = self
                    .artifacts
                    .load_checkpoint(&self.run.run_id)
                    .expect("old checkpoint");
                checkpoint.pending_model_steps.insert(key, ticket);
                self.artifacts
                    .save_checkpoint(&mut checkpoint)
                    .expect("original ticket");
            }
            if self.case.paused() {
                self.control
                    .request_pause(
                        &self.run.job_id,
                        context.job().revision,
                        ipc::unix_time_ms().expect("clock"),
                    )
                    .expect("pause while active");
                assert!(matches!(
                    context.safe_point(context.job().progress.clone(), None),
                    Ok(JobControl::Paused)
                ));
                return JobStepOutcome::Stopped;
            }
            return retry(context);
        }
        if self.case.paused() {
            assert_eq!(attempt, 1, "resume is not a fresh submission");
        }
        let mut checkpoint = match recover(
            context,
            &self.store,
            &self.artifacts,
            &self.run,
            FormalStepKind::DailyEvent,
        ) {
            Ok(checkpoint) => checkpoint,
            Err(failure) if failure.stopped => {
                assert!(matches!(
                    self.case,
                    Case::LegacyLost
                        | Case::LegacyPausedLost
                        | Case::LegacyWrongScope
                        | Case::LegacyStale
                        | Case::DamagedCheckpoint
                ));
                self.completed.store(true, Ordering::SeqCst);
                return JobStepOutcome::Stopped;
            }
            Err(failure) => panic!("unexpected recovery error: {}", failure.code),
        };
        if self.case == Case::BadTarget {
            let failure = preserve_unverified_ticket(
                context,
                &checkpoint,
                FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch"),
            );
            assert!(failure.stopped);
            self.completed.store(true, Ordering::SeqCst);
            return JobStepOutcome::Stopped;
        }
        bind(context, &request, &checkpoint).expect("bind under actual queue owner");
        if let Some(recovered) = checkpoint.pending_model_steps.get(&key) {
            assert_eq!(recovered.job_ref.attempt, 1);
            assert_eq!(
                effect_checkpoint_revision(context.step()),
                Some(checkpoint.checkpoint_revision)
            );
            self.completed.store(true, Ordering::SeqCst);
            return JobStepOutcome::Succeeded(
                TaskProgress::new(1, Some(1), None).expect("step progress"),
            );
        }
        let result = submit_and_persist(
            context,
            |admit| {
                if self.case == Case::BeforeAdmission && attempt == 1 {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_sidecar_timeout",
                    ));
                }
                assert!(admit());
                self.sends.fetch_add(1, Ordering::SeqCst);
                if self.case == Case::LostReply {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_sidecar_timeout",
                    ));
                }
                Ok(serde_json::from_value(
                    serde_json::to_value(&ticket.job_ref).expect("serialize fixture"),
                )
                .expect("serialize fixture"))
            },
            |context, reply| {
                assert!(has_pending_effect_dispatch(context.job()));
                if self.case == Case::FailedCheckpoint {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_artifact_store_unavailable",
                    ));
                }
                let accepted = FormalModelStepTicket {
                    job_ref: reply.into(),
                    ..ticket.clone()
                };
                checkpoint.pending_model_steps.insert(key.clone(), accepted);
                context
                    .lease_guard()
                    .with_recovery_checkpoint_fence(|| {
                        self.artifacts.save_checkpoint(&mut checkpoint)
                    })
                    .expect("lease")
                    .expect("save ticket");
                Ok(((), checkpoint.checkpoint_revision))
            },
        );
        match result {
            Err(error) if error.stopped => {
                assert!(matches!(
                    self.case,
                    Case::LostReply | Case::FailedCheckpoint
                ));
                self.completed.store(true, Ordering::SeqCst);
                JobStepOutcome::Stopped
            }
            Err(error) => {
                assert_eq!(self.case, Case::BeforeAdmission);
                assert_eq!(error.retryability, Retryability::Automatic);
                retry(context)
            }
            Ok(()) if self.case == Case::BeforeAdmission => {
                self.completed.store(true, Ordering::SeqCst);
                JobStepOutcome::Succeeded(
                    TaskProgress::new(1, Some(1), None).expect("step progress"),
                )
            }
            Ok(()) => retry(context),
        }
    }
}

fn assert_offline_observation(probe: &DispatchProbe, job: &JobRecord, confirmed: u64, gaps: u64) {
    let mut job = job.clone();
    let now = ipc::unix_time_ms()
        .expect("clock")
        .max(job.updated_at_unix_ms);
    yichen_jobs::cancel_job_record_after_worker_stop(
        &mut job,
        yichen_contracts::JobCancellation {
            requested_by: "owner".to_owned(),
            requested_at_unix_ms: now,
            reason_key: None,
        },
        now,
    )
    .expect("offline settlement");
    assert_eq!(job.state, JobState::Cancelled);
    assert_eq!(job.current_step_id, None);
    let mut run = probe.run.clone();
    run.status = FormalRunStatus::Cancelled;
    let settlement = OfflineRepairFormalSettlement {
        cancelled: vec![yichen_xingshi_runtime::OfflineRepairCancelledFormalJob { run, job }],
        cancelled_runs_without_jobs: vec![],
        cancelled_job_count: 1,
        cancelled_formal_run_count: 1,
        cancelled_organizer_run_count: 0,
    };
    let result = cancel_settled_recovery_model_runs(
        &probe.artifacts,
        &settlement,
        |run, job| require_accounted(job, &probe.store, &probe.artifacts, run),
        |_, receipt| {
            assert_eq!(receipt.attempt, 1);
            Ok("cancelled".to_owned())
        },
    );
    assert_eq!(
        (result.confirmed_count, result.gap_count),
        (confirmed, gaps),
        "{:?}",
        probe.case
    );
    if gaps > 0 {
        assert_eq!(result.gaps[0].beichen_run_id, None);
    }
}

#[test]
#[ignore = "requires the isolated Windows PostgreSQL runtime, no model or personal workspace"]
fn formal_dispatch_restart_never_reissues_unconfirmed_admission() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .expect("runtime path");
    let temp = tempfile::Builder::new()
        .prefix("yc-dispatch-")
        .tempdir()
        .expect("isolated root");
    let root = temp.path().canonicalize().expect("resolved root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("test credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start fixture database");
    let catalog = manager.database_catalog().expect("catalog");
    let workspace = WorkspaceDatabaseKey::new("e".repeat(32)).expect("workspace");
    let target = DatabaseTarget::workspace(&workspace);
    catalog
        .ensure_workspace_database(&workspace)
        .expect("database");
    catalog
        .apply_migrations(
            &target,
            &yichen_jobs::job_migration_set().expect("migration contract"),
        )
        .expect("queue schema");
    catalog
        .apply_migrations(
            &target,
            &yichen_xingshi_runtime::xingshi_formal_migration_set().expect("migration contract"),
        )
        .expect("formal schema");

    for case in [
        Case::LegacyLost,
        Case::LegacyKnown,
        Case::LegacyPausedLost,
        Case::LegacyPausedKnown,
        Case::LegacyStale,
        Case::LegacyWrongScope,
        Case::LegacyCancelled,
        Case::BadTarget,
        Case::BeforeAdmission,
        Case::LostReply,
        Case::FailedCheckpoint,
        Case::DamagedCheckpoint,
        Case::Exhausted,
        Case::SavedTicket,
    ] {
        let mut run = test_run();
        run.task_kind = FormalTaskKind::DailyEvent;
        run.period_key = "2026-09-05".to_owned();
        run.workspace_id = format!("workspace-{case:?}");
        run.run_id = format!("run-{case:?}");
        run.job_id = format!("job-{case:?}");
        let mut job = yichen_xingshi_runtime::build_formal_job(
            &run,
            ipc::fresh_trace().expect("fixture trace"),
            "owner",
        )
        .expect("business step");
        job.steps.retain(|step| step.step_id == "03-daily-event");
        assert_eq!(job.steps.len(), 1);
        let mut writer = catalog.connect(&target).expect("fixture connection");
        if case == Case::Exhausted {
            job.steps[0].max_attempts = 1;
        }
        if case.legacy() {
            external_access::postgres_tests::insert_run(&mut writer, &run);
            let prior = if case == Case::LegacyStale { 2_i32 } else { 1 };
            writer.execute("INSERT INTO yichen_xingshi.formal_steps
                (run_id,step_id,step_kind,status,attempt,input_sha256,input_artifact_refs_json,started_at_unix_ms)
                VALUES ($1,'03-daily-event','daily_event','running',$2,repeat('a',64),'[]'::jsonb,1)",
                &[&run.run_id,&prior]).expect("legacy started row");
        }
        let artifacts =
            FormalHostArtifactStore::new(root.join(&run.job_id)).expect("artifact root");
        let mut initial = FormalRunCheckpoint {
            run_id: run.run_id.clone(),
            ..Default::default()
        };
        artifacts
            .save_checkpoint(&mut initial)
            .expect("pre-dispatch state");
        let job_id = run.job_id.clone();
        let current = artifacts
            .checkpoint_path(&run.run_id)
            .expect("checkpoint path");
        let probe = Arc::new(DispatchProbe {
            case,
            run,
            store: PostgresXingshiFormalStore::new(writer),
            control: PostgresJobQueue::new(catalog.connect(&target).expect("control connection")),
            artifacts,
            sends: AtomicU64::new(0),
            completed: AtomicBool::new(false),
        });
        let handlers = Arc::new(JobHandlerRegistry::default());
        handlers
            .register("xingshi.formal.daily_event", probe.clone())
            .expect("register probe");
        let open = || {
            let queue = Arc::new(PostgresJobQueue::new(
                catalog.connect(&target).expect("fixture connection"),
            ));
            let executor = JobExecutor::new(
                queue.clone(),
                handlers.clone(),
                JobQueueLimits {
                    max_concurrent: 1,
                    lease_duration_ms: 20_000,
                },
            )
            .expect("executor");
            (queue, executor)
        };
        {
            let (queue, worker) = open();
            queue
                .enqueue(job, ipc::unix_time_ms().expect("enqueue at current time"))
                .expect("enqueue at current time");
            assert!(
                worker
                    .run_once("original-worker")
                    .expect("execute fixture attempt")
            );
        }
        if matches!(case, Case::DamagedCheckpoint | Case::Exhausted) {
            fs::write(&current, b"damaged").expect("inject torn primary");
        }
        let (queue, worker) = open();
        let original = queue.get(&job_id).expect("job state").expect("job");
        let accounted = |job: &JobRecord| {
            require_accounted(job, &probe.store, &probe.artifacts, &probe.run).is_ok()
        };
        assert!(needs_accounting(&original), "{case:?}");
        match case {
            Case::LegacyPausedKnown | Case::SavedTicket => {
                assert_offline_observation(&probe, &original, 1, 0)
            }
            Case::LegacyStale => assert_offline_observation(&probe, &original, 1, 1),
            Case::LegacyLost | Case::LostReply => {
                assert_offline_observation(&probe, &original, 0, 1)
            }
            _ => {}
        }
        assert_eq!(
            accounted(&original),
            matches!(
                case,
                Case::LegacyKnown
                    | Case::LegacyPausedKnown
                    | Case::BeforeAdmission
                    | Case::SavedTicket
                    | Case::BadTarget
            ),
            "{case:?}"
        );
        if case.paused() {
            assert_eq!(original.state, JobState::Paused);
            queue
                .resume(
                    &job_id,
                    original.revision,
                    ipc::unix_time_ms().expect("clock"),
                )
                .expect("resume after restart");
        }
        if case == Case::LegacyCancelled {
            let now = ipc::unix_time_ms().expect("clock");
            let cancelled = queue
                .request_cancel(
                    &job_id,
                    original.revision,
                    yichen_contracts::JobCancellation {
                        requested_by: "owner".to_owned(),
                        requested_at_unix_ms: now,
                        reason_key: None,
                    },
                    now,
                )
                .expect("simulate cancellation by the previous release");
            assert_eq!(cancelled.state, JobState::Cancelled);
            assert!(
                !accounted(&cancelled),
                "cancellation is not a model receipt"
            );
        }
        if matches!(case, Case::LegacyCancelled | Case::Exhausted) {
            if case == Case::Exhausted {
                assert_eq!(original.state, JobState::Failed);
                assert_eq!(
                    fs::read(&current).expect("original still present"),
                    b"damaged"
                );
            }
            assert!(!worker.run_once("new-worker").expect("no implicit recovery"));
            assert_eq!(probe.sends.load(Ordering::SeqCst), 1);
            continue;
        }
        let _ = worker
            .run_once("new-worker")
            .expect("execute fixture attempt");
        assert!(
            !worker
                .run_once("third-worker")
                .expect("execute fixture attempt"),
            "{case:?}"
        );
        let result = queue
            .get(&job_id)
            .expect("read queue")
            .expect("original job");
        let success = matches!(
            case,
            Case::LegacyKnown | Case::LegacyPausedKnown | Case::BeforeAdmission | Case::SavedTicket
        );
        assert_eq!(
            result.state,
            if success {
                JobState::Succeeded
            } else {
                JobState::Interrupted
            },
            "{case:?}"
        );
        assert_eq!(has_pending_effect_dispatch(&result), !success, "{case:?}");
        assert_eq!(accounted(&result), success, "{case:?}");
        if case == Case::BadTarget {
            assert_offline_observation(&probe, &result, 1, 1);
        }
        assert_eq!(probe.sends.load(Ordering::SeqCst), 1, "{case:?}");
        assert!(
            probe.completed.load(Ordering::SeqCst),
            "handler did not reach its assertion: {case:?}"
        );
        if case == Case::DamagedCheckpoint {
            assert_eq!(
                fs::read(&current).expect("read damaged primary"),
                b"damaged",
                "do not overwrite newer evidence with the old backup"
            );
        }
    }
    manager
        .stop(yichen_runtime::StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
}
